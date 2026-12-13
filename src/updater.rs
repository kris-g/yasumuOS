//! GitHub Releases OTA update checker, SHA-256 verifier, and installer for yasumuOS.

use crate::crypto::Sha256;
use anyhow::{anyhow, bail, Context, Result};
use constant_time_eq::constant_time_eq;
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Resolves the updater log file path when debug logging is enabled.
/// Writes directly to `/mnt/mmc/yasumu-logs/updater.log` (falling back to `/var/log/yasumu-updater.log`)
/// on hardware so toggling Debug Logging takes effect immediately without requiring a daemon restart.
pub fn updater_log_path(data_dir: &Path, dev_mode: bool, logging_enabled: bool) -> Option<PathBuf> {
    if !logging_enabled {
        return None;
    }
    if dev_mode {
        return Some(data_dir.join("updater.log"));
    }
    let mmc_dir = Path::new("/mnt/mmc/yasumu-logs");
    if fs::create_dir_all(mmc_dir).is_ok() {
        Some(mmc_dir.join("updater.log"))
    } else {
        Some(PathBuf::from("/var/log/yasumu-updater.log"))
    }
}

/// Logs an updater diagnostic line to stderr and, if `log_file` is provided, appends it with a UTC timestamp.
pub fn log_updater(log_file: Option<&Path>, msg: &str) {
    eprintln!("[yasumu-updater] {}", msg);
    if let Some(path) = log_file {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
            let ts = chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC");
            let _ = writeln!(f, "[{}] [yasumu-updater] {}", ts, msg);
        }
    }
}

pub const DEFAULT_RELEASES_API_URL: &str =
    "https://api.github.com/repos/t0mg/yasumuOS/releases/latest";
pub const INSTALLER_ASSET_NAME: &str = "yasumuOS-installer.tar.gz";
pub const CHECKSUMS_ASSET_NAME: &str = "SHA256SUMS";
pub const CURRENT_PKG_VERSION: &str = crate::APP_SEMVER;

/// Metadata for a verified-eligible GitHub release ready to install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableRelease {
    pub version: String,
    pub release_url: String,
    pub tarball_url: String,
    pub checksums_url: String,
}

/// Public API response for `GET /api/update/check`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateCheckResponse {
    pub current_version: String,
    pub update_available: bool,
    pub latest_version: Option<String>,
    pub release_url: Option<String>,
}

/// Lifecycle stage of an in-flight OTA update job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStage {
    Idle,
    Downloading,
    Verifying,
    Installing,
    Rebooting,
    Failed,
}

impl UpdateStage {
    pub fn is_active(self) -> bool {
        matches!(
            self,
            UpdateStage::Downloading
                | UpdateStage::Verifying
                | UpdateStage::Installing
                | UpdateStage::Rebooting
        )
    }
}

/// Public API response for `GET /api/update/status` and `POST /api/update/install`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateStatusResponse {
    pub stage: UpdateStage,
    pub target_version: Option<String>,
    pub error: Option<String>,
    pub error_code: Option<String>,
}

/// Shared runtime state held by the daemon for OTA updates.
#[derive(Debug, Clone)]
pub struct UpdateRuntimeState {
    pub latest_release: Option<AvailableRelease>,
    pub stage: UpdateStage,
    pub target_version: Option<String>,
    pub error: Option<String>,
    pub error_code: Option<String>,
}

impl Default for UpdateRuntimeState {
    fn default() -> Self {
        Self {
            latest_release: None,
            stage: UpdateStage::Idle,
            target_version: None,
            error: None,
            error_code: None,
        }
    }
}

impl UpdateRuntimeState {
    pub fn status_response(&self) -> UpdateStatusResponse {
        UpdateStatusResponse {
            stage: self.stage,
            target_version: self.target_version.clone(),
            error: self.error.clone(),
            error_code: self.error_code.clone(),
        }
    }
}

/// Maps an internal updater error into a stable i18n error code for the Web Portal UI.
pub fn classify_update_error(err: &anyhow::Error) -> &'static str {
    let msg = format!("{:#}", err).to_ascii_lowercase();
    if msg.contains("checksum mismatch") || msg.contains("sha256sums") {
        "checksum_mismatch"
    } else if msg.contains("download") || msg.contains("curl") {
        "download_failed"
    } else if msg.contains("archive") || msg.contains("tar") || msg.contains("gzip") {
        "archive_invalid"
    } else if msg.contains("binary verification") || msg.contains("yasumu --version") {
        "binary_invalid"
    } else if msg.contains("install.sh") {
        "install_failed"
    } else {
        "update_failed"
    }
}

#[derive(Debug, Deserialize)]
struct GithubReleaseAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubReleaseAsset>,
}

/// Returns the GitHub releases API URL, allowing override via `YASUMU_UPDATE_API_URL` for testing.
pub fn releases_api_url() -> String {
    std::env::var("YASUMU_UPDATE_API_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_RELEASES_API_URL.to_string())
}

/// Returns true if `YASUMU_UPDATE_API_URL` is explicitly overridden (used for local dev/tests).
pub fn has_custom_api_url() -> bool {
    std::env::var("YASUMU_UPDATE_API_URL")
        .ok()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
}

/// Parses a `MAJOR.MINOR.PATCH` semver string (with optional leading `v`/`V` and trailing metadata).
/// Rejects prerelease versions (containing `-` before whitespace) so only stable releases match.
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim();
    let without_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    // Stop at whitespace (e.g. "v0.1.1 (abc1234)") or build metadata "+"
    let core = without_v
        .split([' ', '+'])
        .next()
        .unwrap_or("");
    // Reject prerelease tags such as "0.2.0-rc.1"
    if core.contains('-') {
        return None;
    }
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Formats a normalized version tag (`vX.Y.Z`) from a parsed semver tuple.
fn format_semver((major, minor, patch): (u64, u64, u64)) -> String {
    format!("v{}.{}.{}", major, minor, patch)
}

/// Returns `true` if `candidate` is a valid stable semver strictly greater than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

fn is_allowed_download_url(url: &str, allow_http: bool) -> bool {
    url.starts_with("https://") || (allow_http && url.starts_with("http://"))
}

/// Parses a GitHub `/releases/latest` JSON payload and determines whether an installable update
/// exists relative to `current_version`. Strictly requires both `yasumuOS-installer.tar.gz` and
/// `SHA256SUMS` assets.
pub fn parse_release_response(
    json_str: &str,
    current_version: &str,
    allow_http_assets: bool,
) -> Result<(UpdateCheckResponse, Option<AvailableRelease>)> {
    let release: GithubRelease =
        serde_json::from_str(json_str).context("parse GitHub release JSON")?;
    let current_norm = parse_semver(current_version)
        .map(format_semver)
        .unwrap_or_else(|| format!("v{}", current_version.trim_start_matches(['v', 'V'])));

    if release.draft || release.prerelease {
        return Ok((
            UpdateCheckResponse {
                current_version: current_norm,
                update_available: false,
                latest_version: None,
                release_url: None,
            },
            None,
        ));
    }

    let Some(cand_ver) = parse_semver(&release.tag_name) else {
        return Ok((
            UpdateCheckResponse {
                current_version: current_norm,
                update_available: false,
                latest_version: None,
                release_url: None,
            },
            None,
        ));
    };

    let cand_norm = format_semver(cand_ver);
    if !is_newer_version(current_version, &release.tag_name) {
        return Ok((
            UpdateCheckResponse {
                current_version: current_norm,
                update_available: false,
                latest_version: Some(cand_norm),
                release_url: if release.html_url.is_empty() {
                    None
                } else {
                    Some(release.html_url)
                },
            },
            None,
        ));
    }

    let tarball_url = release
        .assets
        .iter()
        .find(|a| a.name == INSTALLER_ASSET_NAME)
        .map(|a| a.browser_download_url.clone())
        .filter(|u| is_allowed_download_url(u, allow_http_assets));

    let checksums_url = release
        .assets
        .iter()
        .find(|a| a.name == CHECKSUMS_ASSET_NAME)
        .map(|a| a.browser_download_url.clone())
        .filter(|u| is_allowed_download_url(u, allow_http_assets));

    match (tarball_url, checksums_url) {
        (Some(tarball_url), Some(checksums_url)) => {
            let release_url = if release.html_url.is_empty() {
                format!(
                    "https://github.com/t0mg/yasumuOS/releases/tag/{}",
                    release.tag_name
                )
            } else {
                release.html_url
            };
            let avail = AvailableRelease {
                version: cand_norm.clone(),
                release_url: release_url.clone(),
                tarball_url,
                checksums_url,
            };
            Ok((
                UpdateCheckResponse {
                    current_version: current_norm,
                    update_available: true,
                    latest_version: Some(cand_norm),
                    release_url: Some(release_url),
                },
                Some(avail),
            ))
        }
        _ => {
            eprintln!(
                "[yasumu-updater] release {} is missing required {} or {} asset; skipping",
                release.tag_name, INSTALLER_ASSET_NAME, CHECKSUMS_ASSET_NAME
            );
            Ok((
                UpdateCheckResponse {
                    current_version: current_norm,
                    update_available: false,
                    latest_version: Some(cand_norm),
                    release_url: None,
                },
                None,
            ))
        }
    }
}

/// Queries the GitHub Releases API for the latest stable yasumuOS release.
pub fn check_latest_release() -> Result<(UpdateCheckResponse, Option<AvailableRelease>)> {
    check_latest_release_with_log(None)
}

pub fn check_latest_release_with_log(
    log_file: Option<&Path>,
) -> Result<(UpdateCheckResponse, Option<AvailableRelease>)> {
    let url = releases_api_url();
    let allow_http = has_custom_api_url();
    log_updater(
        log_file,
        &format!(
            "checking for updates: url={} current={}",
            url, CURRENT_PKG_VERSION
        ),
    );
    match check_latest_release_from(&url, CURRENT_PKG_VERSION, allow_http) {
        Ok((resp, avail)) => {
            if let Some(ref rel) = avail {
                log_updater(
                    log_file,
                    &format!(
                        "update available: {} -> {} (release_url={}, tarball={}, checksums={})",
                        resp.current_version,
                        rel.version,
                        rel.release_url,
                        rel.tarball_url,
                        rel.checksums_url
                    ),
                );
            } else {
                log_updater(
                    log_file,
                    &format!(
                        "no installable update: current={} latest={:?}",
                        resp.current_version, resp.latest_version
                    ),
                );
            }
            Ok((resp, avail))
        }
        Err(e) => {
            log_updater(log_file, &format!("update check error: {:#}", e));
            Err(e)
        }
    }
}

pub fn check_latest_release_from(
    api_url: &str,
    current_version: &str,
    allow_http_assets: bool,
) -> Result<(UpdateCheckResponse, Option<AvailableRelease>)> {
    let ua = format!("User-Agent: yasumuOS/{}", CURRENT_PKG_VERSION);
    let output = Command::new("curl")
        .args([
            "-fsSL",
            "--connect-timeout",
            "10",
            "--max-time",
            "20",
            "-H",
            &ua,
            "-H",
            "Accept: application/vnd.github+json",
            api_url,
        ])
        .output()
        .context("spawn curl for release check")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "GitHub release check failed ({}): {}",
            output.status,
            stderr.trim()
        );
    }

    let body = String::from_utf8_lossy(&output.stdout);
    parse_release_response(&body, current_version, allow_http_assets)
}

/// Parses a `SHA256SUMS` file and extracts the lowercase 64-char hex digest for `target_filename`.
pub fn parse_sha256sums(content: &str, target_filename: &str) -> Option<String> {
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let rest = parts.next()?;
        let fname = rest.trim_start_matches('*').trim_start_matches("./");
        let base = fname.rsplit('/').next().unwrap_or(fname);
        if base == target_filename
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Streams a file through `crypto::Sha256` and returns its lowercase hex digest.
pub fn sha256_file_hex(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push_str(&format!("{:02x}", b));
    }
    Ok(hex)
}

/// Validates a single relative archive path contains no absolute paths or `..` traversal components.
fn validate_tar_entry_path(entry: &str) -> Result<PathBuf> {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        bail!("empty path in archive");
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        bail!("unsafe absolute path in archive: {}", trimmed);
    }
    let mut clean = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            std::path::Component::Normal(c) => clean.push(c),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => {
                bail!("unsafe path traversal in archive: {}", trimmed);
            }
        }
    }
    if clean.as_os_str().is_empty() {
        bail!("unsafe empty normalized path in archive: {}", trimmed);
    }
    Ok(clean)
}

/// Verifies a newline-delimited tar entry list contains no absolute paths or `..` traversal components.
pub fn validate_tar_entries(listing: &str) -> Result<()> {
    let mut count = 0usize;
    for raw in listing.lines() {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        count += 1;
        validate_tar_entry_path(entry)?;
    }
    if count == 0 {
        bail!("archive is empty");
    }
    Ok(())
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    let mut offset = 0;
    while offset < buf.len() {
        match reader.read(&mut buf[offset..])? {
            0 if offset == 0 => return Ok(false),
            0 => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated tar archive",
                ))
            }
            n => offset += n,
        }
    }
    Ok(true)
}

fn parse_tar_cstr(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn parse_tar_octal(field: &[u8]) -> Result<u64> {
    // Support GNU base-256 extension (high bit set on first byte)
    if let Some(&first) = field.first() {
        if (first & 0x80) != 0 {
            let mut val: u64 = (first & 0x7f) as u64;
            for &b in &field[1..] {
                val = (val << 8) | (b as u64);
            }
            return Ok(val);
        }
    }
    let s = parse_tar_cstr(field);
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(trimmed, 8).with_context(|| format!("invalid tar octal field {:?}", trimmed))
}

fn verify_tar_header_checksum(header: &[u8; 512]) -> Result<()> {
    let expected = parse_tar_octal(&header[148..156]).context("parse tar header checksum")?;
    let mut unsigned_sum: u64 = 0;
    let mut signed_sum: i64 = 0;
    for (i, &b) in header.iter().enumerate() {
        let v = if (148..156).contains(&i) { b' ' } else { b };
        unsigned_sum += v as u64;
        signed_sum += (v as i8) as i64;
    }
    if unsigned_sum != expected && (signed_sum as u64) != expected {
        bail!(
            "tar header checksum mismatch (expected {}, got {})",
            expected,
            unsigned_sum
        );
    }
    Ok(())
}

/// Pure-Rust streaming `.tar.gz` extractor using `flate2::read::GzDecoder`.
/// Avoids BusyBox `tar` `-z` compatibility issues on muOS while strictly validating every path
/// and preserving Unix permission bits.
pub fn extract_tar_gz_safe(tar_gz_path: &Path, dest_dir: &Path) -> Result<usize> {
    let file = File::open(tar_gz_path)
        .with_context(|| format!("open archive {}", tar_gz_path.display()))?;
    let mut decoder = GzDecoder::new(BufReader::new(file));
    fs::create_dir_all(dest_dir)
        .with_context(|| format!("create extract dir {}", dest_dir.display()))?;

    let mut header = [0u8; 512];
    let mut long_name_override: Option<String> = None;
    let mut extracted = 0usize;

    while read_exact_or_eof(&mut decoder, &mut header).context("read tar header from gzip archive")? {
        if header.iter().all(|&b| b == 0) {
            break;
        }
        verify_tar_header_checksum(&header)?;

        let size = parse_tar_octal(&header[124..136]).context("parse tar entry size")?;
        let mode = parse_tar_octal(&header[100..108]).unwrap_or(0o644) as u32;
        let typeflag = header[156];
        let pad = ((512 - (size % 512)) % 512) as u64;

        // GNU long filename ('L') or PAX extended headers ('x', 'g')
        if typeflag == b'L' {
            if size > 64 * 1024 {
                bail!("tar long filename exceeds limit");
            }
            let mut name_buf = vec![0u8; size as usize];
            decoder
                .read_exact(&mut name_buf)
                .context("read tar long filename")?;
            if pad > 0 {
                io::copy(&mut decoder.by_ref().take(pad), &mut io::sink())?;
            }
            long_name_override = Some(parse_tar_cstr(&name_buf));
            continue;
        }
        if typeflag == b'x' || typeflag == b'g' {
            io::copy(&mut decoder.by_ref().take(size + pad), &mut io::sink())
                .context("skip tar PAX header")?;
            continue;
        }

        let entry_name = if let Some(long_name) = long_name_override.take() {
            long_name
        } else {
            let name = parse_tar_cstr(&header[0..100]);
            let prefix = parse_tar_cstr(&header[345..500]);
            if prefix.is_empty() {
                name
            } else {
                format!("{}/{}", prefix, name)
            }
        };

        let rel_path = validate_tar_entry_path(&entry_name)?;
        let out_path = dest_dir.join(&rel_path);

        match typeflag {
            b'5' => {
                fs::create_dir_all(&out_path)
                    .with_context(|| format!("create dir {}", out_path.display()))?;
                if size + pad > 0 {
                    io::copy(&mut decoder.by_ref().take(size + pad), &mut io::sink())?;
                }
                extracted += 1;
            }
            b'0' | 0 => {
                if let Some(parent) = out_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut out_file = File::create(&out_path)
                    .with_context(|| format!("create extracted file {}", out_path.display()))?;
                let copied = io::copy(&mut decoder.by_ref().take(size), &mut out_file)
                    .with_context(|| format!("extract file {}", rel_path.display()))?;
                if copied != size {
                    bail!(
                        "truncated tar file {} (expected {} bytes, got {})",
                        rel_path.display(),
                        size,
                        copied
                    );
                }
                out_file.flush()?;
                drop(out_file);
                let safe_mode = (mode & 0o777) | 0o600;
                fs::set_permissions(&out_path, fs::Permissions::from_mode(safe_mode))?;
                if pad > 0 {
                    io::copy(&mut decoder.by_ref().take(pad), &mut io::sink())?;
                }
                extracted += 1;
            }
            other => {
                bail!("unsupported tar entry type {:?} for {}", other as char, entry_name);
            }
        }
    }

    if extracted == 0 {
        bail!("archive is empty");
    }
    Ok(extracted)
}

fn curl_download(url: &str, dest: &Path, max_time_secs: &str) -> Result<()> {
    let ua = format!("User-Agent: yasumuOS/{}", CURRENT_PKG_VERSION);
    let output = Command::new("curl")
        .args([
            "-fsSL",
            "--connect-timeout",
            "10",
            "--max-time",
            max_time_secs,
            "-H",
            &ua,
            "-o",
            dest.to_string_lossy().as_ref(),
            url,
        ])
        .output()
        .context("spawn curl for download")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("download failed: {}", stderr.trim());
    }
    Ok(())
}

/// Downloads and verifies the release tarball in `work_dir`, returning the extracted installer dir.
/// Runs:
/// 1. Download `SHA256SUMS` and `yasumuOS-installer.tar.gz`
/// 2. Verify SHA-256 checksum strictly
/// 3. Validate tar entry paths and extract
/// 4. Sanity-check extracted `yasumu --version`
pub fn download_and_verify_release<F>(
    release: &AvailableRelease,
    work_dir: &Path,
    on_stage: F,
) -> Result<PathBuf>
where
    F: FnMut(UpdateStage),
{
    download_and_verify_release_with_log(release, work_dir, None, on_stage)
}

pub fn download_and_verify_release_with_log<F>(
    release: &AvailableRelease,
    work_dir: &Path,
    log_file: Option<&Path>,
    mut on_stage: F,
) -> Result<PathBuf>
where
    F: FnMut(UpdateStage),
{
    log_updater(
        log_file,
        &format!(
            "starting update to {} (work_dir={})",
            release.version,
            work_dir.display()
        ),
    );
    let _ = fs::remove_dir_all(work_dir);
    fs::create_dir_all(work_dir)
        .with_context(|| format!("create update work dir {}", work_dir.display()))?;

    on_stage(UpdateStage::Downloading);
    let sums_path = work_dir.join(CHECKSUMS_ASSET_NAME);
    let tar_path = work_dir.join(INSTALLER_ASSET_NAME);

    log_updater(
        log_file,
        &format!("downloading {} from {}", CHECKSUMS_ASSET_NAME, release.checksums_url),
    );
    curl_download(&release.checksums_url, &sums_path, "30")
        .context("download SHA256SUMS")?;
    log_updater(
        log_file,
        &format!("downloading {} from {}", INSTALLER_ASSET_NAME, release.tarball_url),
    );
    curl_download(&release.tarball_url, &tar_path, "180")
        .context("download installer archive")?;
    let tar_size = fs::metadata(&tar_path).map(|m| m.len()).unwrap_or(0);
    log_updater(
        log_file,
        &format!("downloaded {} ({} bytes)", INSTALLER_ASSET_NAME, tar_size),
    );

    on_stage(UpdateStage::Verifying);
    let sums_raw = fs::read_to_string(&sums_path).context("read SHA256SUMS")?;
    let expected_hash = parse_sha256sums(&sums_raw, INSTALLER_ASSET_NAME)
        .ok_or_else(|| anyhow!("SHA256SUMS missing entry for {}", INSTALLER_ASSET_NAME))?;
    let actual_hash = sha256_file_hex(&tar_path).context("compute archive SHA-256")?;

    if !constant_time_eq(expected_hash.as_bytes(), actual_hash.as_bytes()) {
        log_updater(
            log_file,
            &format!(
                "SHA-256 mismatch: expected={} actual={}",
                expected_hash, actual_hash
            ),
        );
        bail!("SHA-256 checksum mismatch");
    }
    log_updater(log_file, &format!("SHA-256 verified OK ({})", actual_hash));

    let extract_dir = work_dir.join("extract");
    let extracted_count =
        extract_tar_gz_safe(&tar_path, &extract_dir).context("extract installer archive")?;
    log_updater(
        log_file,
        &format!("extracted {} archive entries OK", extracted_count),
    );

    let installer_dir = extract_dir.join("yasumuOS-installer");
    let bin_path = installer_dir.join("yasumu");
    let script_path = installer_dir.join("install.sh");
    if !bin_path.is_file() || !script_path.is_file() {
        bail!("installer archive missing yasumu binary or install.sh");
    }

    // Sanity check: ensure the new binary is executable on this architecture
    let ver_out = Command::new(&bin_path)
        .arg("--version")
        .output()
        .context("run extracted yasumu --version")?;
    if !ver_out.status.success() {
        bail!("binary verification failed (non-zero exit)");
    }
    let ver_stdout = String::from_utf8_lossy(&ver_out.stdout);
    if !ver_stdout.to_ascii_lowercase().contains("yasumu") {
        bail!("binary verification failed (unexpected version output)");
    }
    log_updater(
        log_file,
        &format!("binary sanity check OK: {}", ver_stdout.trim()),
    );

    Ok(installer_dir)
}

/// Runs the extracted `install.sh` script on hardware.
pub fn run_install_script(installer_dir: &Path, log_file: Option<&Path>) -> Result<()> {
    let script_path = installer_dir.join("install.sh");
    log_updater(
        log_file,
        &format!("executing {}", script_path.display()),
    );
    let output = Command::new("/bin/sh")
        .arg(&script_path)
        .output()
        .context("run install.sh")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stdout.trim().is_empty() {
        log_updater(log_file, &format!("install.sh stdout: {}", stdout.trim()));
    }
    if !stderr.trim().is_empty() {
        log_updater(log_file, &format!("install.sh stderr: {}", stderr.trim()));
    }
    if !output.status.success() {
        bail!("install.sh failed: {}", stderr.trim());
    }
    let _ = Command::new("sync").status();
    log_updater(log_file, "install.sh completed successfully");
    Ok(())
}

/// Triggers a clean muOS/Linux reboot after an update.
pub fn trigger_reboot() {
    let _ = Command::new("sync").status();
    if Path::new("/opt/muos/script/system/halt.sh").is_file() {
        let _ = Command::new("/opt/muos/script/system/halt.sh")
            .arg("reboot")
            .status();
    }
    let _ = Command::new("reboot").status();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::thread;

    #[test]
    fn test_semver_parsing_and_comparison() {
        assert_eq!(parse_semver("0.1.1"), Some((0, 1, 1)));
        assert_eq!(parse_semver("v0.2.0"), Some((0, 2, 0)));
        assert_eq!(parse_semver("V1.10.3"), Some((1, 10, 3)));
        assert_eq!(parse_semver("v0.1.1 (abc1234)"), Some((0, 1, 1)));
        assert_eq!(parse_semver("v0.2.0-rc1"), None);
        assert_eq!(parse_semver("invalid"), None);
        assert_eq!(parse_semver("1.2"), None);

        assert!(is_newer_version("0.1.1", "v0.1.2"));
        assert!(is_newer_version("0.1.1", "v0.2.0"));
        assert!(is_newer_version("0.1.1", "v1.0.0"));
        assert!(!is_newer_version("0.1.1", "v0.1.1"));
        assert!(!is_newer_version("0.2.0", "v0.1.9"));
        assert!(!is_newer_version("0.1.1", "v0.2.0-beta.1"));
    }

    #[test]
    fn test_parse_sha256sums() {
        let hash1 = "a".repeat(64);
        let hash2 = "0123456789abcdef".repeat(4);
        let content = format!(
            "# comment\n{}  yasumuOS.muxapp\n{} *./yasumuOS-installer.tar.gz\n",
            hash1,
            hash2.to_ascii_uppercase()
        );
        assert_eq!(
            parse_sha256sums(&content, "yasumuOS-installer.tar.gz"),
            Some(hash2)
        );
        assert_eq!(parse_sha256sums(&content, "yasumuOS.muxapp"), Some(hash1));
        assert_eq!(parse_sha256sums(&content, "missing.tar.gz"), None);
        assert_eq!(
            parse_sha256sums("short  yasumuOS-installer.tar.gz\n", "yasumuOS-installer.tar.gz"),
            None
        );
    }

    #[test]
    fn test_validate_tar_entries() {
        assert!(validate_tar_entries(
            "yasumuOS-installer/\nyasumuOS-installer/yasumu\nyasumuOS-installer/install.sh\n"
        )
        .is_ok());
        assert!(validate_tar_entries("../etc/passwd\n").is_err());
        assert!(validate_tar_entries("/etc/passwd\n").is_err());
        assert!(validate_tar_entries("yasumuOS-installer/../../evil\n").is_err());
        assert!(validate_tar_entries("").is_err());
    }

    #[test]
    fn test_parse_release_response_requires_checksums_and_tarball() {
        let complete_json = r#"{
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/t0mg/yasumuOS/releases/tag/v0.2.0",
            "draft": false,
            "prerelease": false,
            "assets": [
                {"name": "yasumuOS-installer.tar.gz", "browser_download_url": "https://example.com/yasumuOS-installer.tar.gz"},
                {"name": "SHA256SUMS", "browser_download_url": "https://example.com/SHA256SUMS"}
            ]
        }"#;
        let (resp, avail) = parse_release_response(complete_json, "0.1.1", false).unwrap();
        assert!(resp.update_available);
        assert_eq!(resp.latest_version.as_deref(), Some("v0.2.0"));
        assert!(avail.is_some());

        // Missing SHA256SUMS must be rejected strictly
        let missing_sums_json = r#"{
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/t0mg/yasumuOS/releases/tag/v0.2.0",
            "draft": false,
            "prerelease": false,
            "assets": [
                {"name": "yasumuOS-installer.tar.gz", "browser_download_url": "https://example.com/yasumuOS-installer.tar.gz"}
            ]
        }"#;
        let (resp2, avail2) = parse_release_response(missing_sums_json, "0.1.1", false).unwrap();
        assert!(!resp2.update_available);
        assert!(avail2.is_none());

        // Prerelease must be ignored
        let prerelease_json = r#"{
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/t0mg/yasumuOS/releases/tag/v0.2.0",
            "draft": false,
            "prerelease": true,
            "assets": [
                {"name": "yasumuOS-installer.tar.gz", "browser_download_url": "https://example.com/yasumuOS-installer.tar.gz"},
                {"name": "SHA256SUMS", "browser_download_url": "https://example.com/SHA256SUMS"}
            ]
        }"#;
        let (resp3, avail3) = parse_release_response(prerelease_json, "0.1.1", false).unwrap();
        assert!(!resp3.update_available);
        assert!(avail3.is_none());

        // Same version -> not available
        let (resp4, avail4) = parse_release_response(complete_json, "0.2.0", false).unwrap();
        assert!(!resp4.update_available);
        assert!(avail4.is_none());
    }

    fn spawn_file_server(files: Vec<(String, Vec<u8>)>) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            for _ in 0..files.len() {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req_buf = [0u8; 2048];
                let n = stream.read(&mut req_buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&req_buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                if let Some((_, body)) = files.iter().find(|(p, _)| p == path) {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    let _ = stream.write_all(body);
                } else {
                    let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                }
            }
        });
        (format!("http://{}", addr), handle)
    }

    #[test]
    fn test_download_and_verify_release_success_and_checksum_mismatch() {
        let tmp = tempfile::tempdir().unwrap();
        let stage = tmp.path().join("stage/yasumuOS-installer");
        fs::create_dir_all(&stage).unwrap();

        let fake_bin = stage.join("yasumu");
        fs::write(&fake_bin, "#!/bin/sh\necho 'yasumu 0.2.0'\n").unwrap();
        fs::set_permissions(&fake_bin, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(stage.join("install.sh"), "#!/bin/sh\nexit 0\n").unwrap();

        let tar_path = tmp.path().join("yasumuOS-installer.tar.gz");
        let st = Command::new("tar")
            .args([
                "-C",
                tmp.path().join("stage").to_string_lossy().as_ref(),
                "-czf",
                tar_path.to_string_lossy().as_ref(),
                "yasumuOS-installer",
            ])
            .status()
            .unwrap();
        assert!(st.success());

        let tar_bytes = fs::read(&tar_path).unwrap();
        let real_hash = sha256_file_hex(&tar_path).unwrap();
        let good_sums = format!("{}  yasumuOS-installer.tar.gz\n", real_hash).into_bytes();

        // 1. Happy path
        let (base_url, srv) = spawn_file_server(vec![
            ("/SHA256SUMS".to_string(), good_sums),
            ("/yasumuOS-installer.tar.gz".to_string(), tar_bytes.clone()),
        ]);
        let release = AvailableRelease {
            version: "v0.2.0".to_string(),
            release_url: format!("{}/release", base_url),
            tarball_url: format!("{}/yasumuOS-installer.tar.gz", base_url),
            checksums_url: format!("{}/SHA256SUMS", base_url),
        };
        let mut stages = Vec::new();
        let work_dir = tmp.path().join("work_ok");
        let extracted = download_and_verify_release(&release, &work_dir, |s| stages.push(s)).unwrap();
        srv.join().unwrap();
        assert_eq!(stages, vec![UpdateStage::Downloading, UpdateStage::Verifying]);
        assert!(extracted.join("install.sh").is_file());

        // 2. Checksum mismatch must fail
        let bad_sums = format!("{}  yasumuOS-installer.tar.gz\n", "0".repeat(64)).into_bytes();
        let (base_url2, srv2) = spawn_file_server(vec![
            ("/SHA256SUMS".to_string(), bad_sums),
            ("/yasumuOS-installer.tar.gz".to_string(), tar_bytes),
        ]);
        let release2 = AvailableRelease {
            version: "v0.2.0".to_string(),
            release_url: format!("{}/release", base_url2),
            tarball_url: format!("{}/yasumuOS-installer.tar.gz", base_url2),
            checksums_url: format!("{}/SHA256SUMS", base_url2),
        };
        let work_dir2 = tmp.path().join("work_bad");
        let err = download_and_verify_release(&release2, &work_dir2, |_| {}).unwrap_err();
        srv2.join().unwrap();
        assert!(
            err.to_string().contains("checksum mismatch"),
            "unexpected err: {}",
            err
        );
    }
}
