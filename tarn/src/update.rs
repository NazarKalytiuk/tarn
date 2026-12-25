//! `tarn update`: self-update from GitHub releases.
//!
//! The release archive for each platform carries all three binaries
//! (`tarn`, `tarn-mcp`, `tarn-lsp`) and they are version-locked, so an
//! update replaces every one of them that is installed next to the
//! running `tarn`. Downloads are verified against the release's
//! `tarn-checksums.txt` before anything on disk is touched.

use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const REPO_OWNER: &str = "NazarKalytiuk";
const REPO_NAME: &str = "tarn";
const CHECKSUMS_ASSET: &str = "tarn-checksums.txt";

/// Binaries shipped in every release archive, without the `.exe` suffix.
pub const RELEASE_BINARIES: [&str; 3] = ["tarn", "tarn-mcp", "tarn-lsp"];

/// Information about an available update.
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub is_newer: bool,
    /// Download URL of this platform's archive, when the release has one.
    pub download_url: Option<String>,
    /// Download URL of the release's `tarn-checksums.txt`.
    pub checksums_url: Option<String>,
    /// File name of this platform's archive, e.g. `tarn-linux-amd64.tar.gz`.
    pub asset_name: String,
}

/// How the running binary was installed. What a package manager installed
/// must not be replaced behind its back, or its metadata and the files on
/// disk drift apart.
#[derive(Debug, PartialEq, Eq)]
pub enum InstallKind {
    Homebrew,
    Cargo,
    Standalone,
}

/// Classify an executable path by the package manager that owns it.
pub fn install_kind(exe: &Path) -> InstallKind {
    let path = exe.to_string_lossy().replace('\\', "/");
    if path.contains("/Cellar/") || path.contains("/homebrew/") || path.contains("/linuxbrew/") {
        InstallKind::Homebrew
    } else if path.contains("/.cargo/bin/") {
        InstallKind::Cargo
    } else {
        InstallKind::Standalone
    }
}

/// The command that gets `version` instead of `tarn update`, if the binary
/// belongs to a package manager. New releases are neither in the Homebrew
/// tap nor on crates.io, so `brew upgrade` and `cargo install tarn` would
/// stay at an old one.
pub fn package_manager_hint(kind: &InstallKind, version: &str) -> Option<String> {
    match kind {
        InstallKind::Homebrew => Some(format!(
            "brew uninstall tarn && curl -fsSL https://raw.githubusercontent.com/{REPO_OWNER}/{REPO_NAME}/main/install.sh | sh"
        )),
        InstallKind::Cargo => Some(format!(
            "cargo install --git https://github.com/{REPO_OWNER}/{REPO_NAME} --tag v{version} --locked tarn tarn-mcp tarn-lsp"
        )),
        InstallKind::Standalone => None,
    }
}

/// Check GitHub releases for the latest version.
pub fn check_for_update() -> Result<UpdateInfo, String> {
    let current = env!("CARGO_PKG_VERSION");
    let target = get_target()?;

    let client = http_client(15)?;
    let url = format!(
        "https://api.github.com/repos/{}/{}/releases/latest",
        REPO_OWNER, REPO_NAME
    );
    let resp = client
        .get(&url)
        .send()
        .map_err(|e| format!("Failed to check for updates: {}", e))?;

    if resp.status().as_u16() == 404 {
        return Err("No releases found".to_string());
    }
    if !resp.status().is_success() {
        return Err(format!("GitHub API returned status {}", resp.status()));
    }

    let release: serde_json::Value = resp
        .json()
        .map_err(|e| format!("Failed to parse release info: {}", e))?;

    let tag = release["tag_name"]
        .as_str()
        .ok_or("No tag_name in release")?;
    let latest_version = cli_version_from_tag(tag)
        .ok_or_else(|| format!("Latest release '{}' is not a Tarn CLI release", tag))?;

    let asset_name = archive_name(&target);
    let asset_url = |name: &str| {
        release["assets"].as_array().and_then(|assets| {
            assets
                .iter()
                .find(|a| a["name"].as_str() == Some(name))
                .and_then(|a| a["browser_download_url"].as_str())
                .map(str::to_string)
        })
    };

    Ok(UpdateInfo {
        current_version: current.to_string(),
        is_newer: version_is_newer(current, &latest_version),
        latest_version,
        download_url: asset_url(&asset_name),
        checksums_url: asset_url(CHECKSUMS_ASSET),
        asset_name,
    })
}

/// Download, verify and install the release described by `info`,
/// replacing every Tarn binary that lives next to the running `tarn`.
/// Returns the paths that were written.
pub fn perform_update(info: &UpdateInfo) -> Result<Vec<PathBuf>, String> {
    let url = info
        .download_url
        .as_ref()
        .ok_or("No download URL available for your platform")?;
    let checksums_url = info
        .checksums_url
        .as_ref()
        .ok_or("The release has no tarn-checksums.txt; refusing to install an unverified binary")?;

    let current_exe = std::env::current_exe()
        .map_err(|e| format!("Cannot determine current executable: {}", e))?;
    let install_dir = current_exe
        .parent()
        .ok_or("Cannot determine the install directory")?
        .to_path_buf();

    let client = http_client(120)?;
    eprintln!("Downloading tarn v{}...", info.latest_version);
    let archive = download(&client, url)?;
    let checksums = String::from_utf8(download(&client, checksums_url)?)
        .map_err(|_| "tarn-checksums.txt is not valid UTF-8".to_string())?;

    let expected = checksum_for(&checksums, &info.asset_name)
        .ok_or_else(|| format!("tarn-checksums.txt has no entry for {}", info.asset_name))?;
    verify_sha256(&archive, &expected)?;
    eprintln!("Checksum verified.");

    let binaries = extract_binaries(&archive, &info.asset_name)?;
    let tarn_name = exe_name("tarn");
    if !binaries.iter().any(|(name, _)| *name == tarn_name) {
        return Err("The release archive does not contain tarn".to_string());
    }

    let mut written = Vec::new();
    for (name, bytes) in &binaries {
        let dest = install_dir.join(name);
        // Always replace tarn itself; replace companions only where the
        // user installed them, so an update never adds unexpected files.
        if *name != tarn_name && !dest.exists() {
            continue;
        }
        eprintln!("Installing {}...", dest.display());
        replace_file(&dest, bytes)?;
        written.push(dest);
    }
    Ok(written)
}

fn http_client(timeout_secs: u64) -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .user_agent("tarn-updater")
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {}", e))
}

fn download(client: &reqwest::blocking::Client, url: &str) -> Result<Vec<u8>, String> {
    let resp = client
        .get(url)
        .send()
        .map_err(|e| format!("Download of {} failed: {}", url, e))?;
    if !resp.status().is_success() {
        return Err(format!("Download of {} returned {}", url, resp.status()));
    }
    resp.bytes()
        .map(|b| b.to_vec())
        .map_err(|e| format!("Failed to read {}: {}", url, e))
}

/// `v0.14.1` -> `0.14.1`. Tags of other products in the repository
/// (e.g. `studio-v0.1.0`) are rejected so they can never be installed
/// as the CLI.
pub fn cli_version_from_tag(tag: &str) -> Option<String> {
    let version = tag.strip_prefix('v')?;
    if version.starts_with(|c: char| c.is_ascii_digit()) {
        Some(version.to_string())
    } else {
        None
    }
}

fn archive_name(target: &str) -> String {
    if target.starts_with("windows-") {
        format!("tarn-{}.zip", target)
    } else {
        format!("tarn-{}.tar.gz", target)
    }
}

fn exe_name(binary: &str) -> String {
    format!("{}{}", binary, std::env::consts::EXE_SUFFIX)
}

/// Find the SHA-256 for `file` in `sha256sum`-formatted text.
pub fn checksum_for(checksums: &str, file: &str) -> Option<String> {
    checksums.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let sha = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        (name == file).then(|| sha.to_ascii_lowercase())
    })
}

pub fn verify_sha256(bytes: &[u8], expected: &str) -> Result<(), String> {
    let actual: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect();
    if actual == expected.to_ascii_lowercase() {
        Ok(())
    } else {
        Err(format!(
            "Checksum mismatch: expected {}, got {}",
            expected, actual
        ))
    }
}

/// Pull the release binaries out of a `.tar.gz` or `.zip` archive.
/// Returns `(file name, contents)` for each binary found.
pub fn extract_binaries(
    archive: &[u8],
    asset_name: &str,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    let wanted: Vec<String> = RELEASE_BINARIES.iter().map(|b| exe_name(b)).collect();
    let mut found = Vec::new();

    if asset_name.ends_with(".zip") {
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(archive))
            .map_err(|e| format!("Failed to read archive: {}", e))?;
        for i in 0..zip.len() {
            let mut entry = zip
                .by_index(i)
                .map_err(|e| format!("Archive entry error: {}", e))?;
            let entry_name = entry
                .name()
                .map_err(|e| format!("Archive entry error: {}", e))?;
            let Some(name) = file_name_of(&entry_name) else {
                continue;
            };
            if wanted.contains(&name) {
                let mut bytes = Vec::new();
                entry
                    .read_to_end(&mut bytes)
                    .map_err(|e| format!("Failed to extract {}: {}", name, e))?;
                found.push((name, bytes));
            }
        }
    } else {
        let decoder = flate2::read::GzDecoder::new(archive);
        let mut tar = tar::Archive::new(decoder);
        for entry in tar
            .entries()
            .map_err(|e| format!("Failed to read archive: {}", e))?
        {
            let mut entry = entry.map_err(|e| format!("Archive entry error: {}", e))?;
            let path = entry
                .path()
                .map_err(|e| format!("Path error: {}", e))?
                .to_string_lossy()
                .into_owned();
            let Some(name) = file_name_of(&path) else {
                continue;
            };
            if wanted.contains(&name) {
                let mut bytes = Vec::new();
                entry
                    .read_to_end(&mut bytes)
                    .map_err(|e| format!("Failed to extract {}: {}", name, e))?;
                found.push((name, bytes));
            }
        }
    }
    Ok(found)
}

fn file_name_of(path: &str) -> Option<String> {
    Path::new(path)
        .file_name()
        .and_then(|f| f.to_str())
        .map(str::to_string)
}

/// Atomically replace `dest` with `bytes`.
///
/// The new file is staged in the destination directory, so the final
/// rename never crosses a filesystem boundary. The old file is moved
/// aside first because Windows refuses to overwrite a running
/// executable but does allow renaming it.
pub fn replace_file(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    let staged = sibling(dest, "new");
    let old = sibling(dest, "old");
    let permission_hint = |e: std::io::Error| {
        let hint = if e.kind() == std::io::ErrorKind::PermissionDenied {
            " (permission denied: re-run with the privileges used to install tarn)"
        } else {
            ""
        };
        format!("Failed to write {}: {}{}", dest.display(), e, hint)
    };

    // Left over from a previous update on Windows, where a running
    // binary cannot be deleted.
    let _ = fs::remove_file(&old);
    fs::write(&staged, bytes).map_err(permission_hint)?;
    set_executable(&staged)?;

    let had_old = dest.exists();
    if had_old {
        if let Err(e) = fs::rename(dest, &old) {
            let _ = fs::remove_file(&staged);
            return Err(permission_hint(e));
        }
    }
    if let Err(e) = fs::rename(&staged, dest) {
        if had_old {
            let _ = fs::rename(&old, dest);
        }
        let _ = fs::remove_file(&staged);
        return Err(permission_hint(e));
    }
    let _ = fs::remove_file(&old);
    Ok(())
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}", suffix));
    path.with_file_name(name)
}

#[cfg(unix)]
fn set_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("Failed to set permissions on {}: {}", path.display(), e))
}

#[cfg(not(unix))]
fn set_executable(_path: &Path) -> Result<(), String> {
    Ok(())
}

/// Get the platform target string (e.g., "darwin-arm64", "linux-amd64").
fn get_target() -> Result<String, String> {
    target_for(std::env::consts::OS, std::env::consts::ARCH)
}

fn target_for(os: &str, arch: &str) -> Result<String, String> {
    let os = match os {
        "linux" => "linux",
        "macos" => "darwin",
        "windows" => "windows",
        other => return Err(format!("Unsupported OS: {}", other)),
    };
    let arch = match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => return Err(format!("Unsupported architecture: {}", other)),
    };
    if os == "windows" && arch != "amd64" {
        return Err("Only windows-amd64 builds are published".to_string());
    }
    Ok(format!("{}-{}", os, arch))
}

/// Compare two semver strings. Returns true if `latest` is newer than `current`.
fn version_is_newer(current: &str, latest: &str) -> bool {
    let parse = |v: &str| -> (u32, u32, u32) {
        let parts: Vec<u32> = v.split('.').filter_map(|p| p.parse().ok()).collect();
        (
            parts.first().copied().unwrap_or(0),
            parts.get(1).copied().unwrap_or(0),
            parts.get(2).copied().unwrap_or(0),
        )
    };
    parse(latest) > parse(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn version_comparison_newer() {
        assert!(version_is_newer("0.1.0", "0.2.0"));
        assert!(version_is_newer("0.1.0", "1.0.0"));
        assert!(version_is_newer("1.2.3", "1.2.4"));
        assert!(version_is_newer("0.9.9", "1.0.0"));
    }

    #[test]
    fn version_comparison_same() {
        assert!(!version_is_newer("0.1.0", "0.1.0"));
        assert!(!version_is_newer("1.0.0", "1.0.0"));
    }

    #[test]
    fn version_comparison_older() {
        assert!(!version_is_newer("0.2.0", "0.1.0"));
        assert!(!version_is_newer("1.0.0", "0.9.0"));
    }

    #[test]
    fn targets_cover_every_published_platform() {
        assert_eq!(target_for("linux", "x86_64").unwrap(), "linux-amd64");
        assert_eq!(target_for("linux", "aarch64").unwrap(), "linux-arm64");
        assert_eq!(target_for("macos", "x86_64").unwrap(), "darwin-amd64");
        assert_eq!(target_for("macos", "aarch64").unwrap(), "darwin-arm64");
        assert_eq!(target_for("windows", "x86_64").unwrap(), "windows-amd64");
    }

    #[test]
    fn targets_reject_unpublished_platforms() {
        assert!(target_for("freebsd", "x86_64").is_err());
        assert!(target_for("linux", "riscv64").is_err());
        assert!(target_for("windows", "aarch64").is_err());
    }

    #[test]
    fn archive_name_uses_zip_only_on_windows() {
        assert_eq!(archive_name("windows-amd64"), "tarn-windows-amd64.zip");
        assert_eq!(archive_name("linux-arm64"), "tarn-linux-arm64.tar.gz");
    }

    #[test]
    fn cli_version_from_tag_accepts_only_cli_tags() {
        assert_eq!(cli_version_from_tag("v0.14.1").as_deref(), Some("0.14.1"));
        assert_eq!(cli_version_from_tag("studio-v0.1.0"), None);
        assert_eq!(cli_version_from_tag("zed-v0.1.0"), None);
        assert_eq!(cli_version_from_tag("vnext"), None);
        assert_eq!(cli_version_from_tag("0.14.1"), None);
    }

    #[test]
    fn checksum_for_finds_the_exact_file() {
        let text = "aaa  tarn-linux-amd64.tar.gz\nBBB *tarn-darwin-arm64.tar.gz\n";
        assert_eq!(
            checksum_for(text, "tarn-darwin-arm64.tar.gz").as_deref(),
            Some("bbb")
        );
        assert_eq!(checksum_for(text, "tarn-linux.tar.gz"), None);
    }

    #[test]
    fn verify_sha256_accepts_match_and_rejects_mismatch() {
        // sha256("abc")
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(verify_sha256(b"abc", abc).is_ok());
        assert!(verify_sha256(b"abc", &abc.to_uppercase()).is_ok());
        let err = verify_sha256(b"abd", abc).unwrap_err();
        assert!(err.contains("Checksum mismatch"), "{err}");
    }

    #[test]
    fn install_kind_detects_package_managers() {
        assert_eq!(
            install_kind(Path::new("/opt/homebrew/Cellar/tarn/0.14.1/bin/tarn")),
            InstallKind::Homebrew
        );
        assert_eq!(
            install_kind(Path::new("/home/linuxbrew/.linuxbrew/bin/tarn")),
            InstallKind::Homebrew
        );
        assert_eq!(
            install_kind(Path::new("/home/u/.cargo/bin/tarn")),
            InstallKind::Cargo
        );
        assert_eq!(
            install_kind(Path::new("/usr/local/bin/tarn")),
            InstallKind::Standalone
        );
    }

    #[test]
    fn package_manager_installs_are_sent_to_where_new_releases_are() {
        let hint = |kind| package_manager_hint(&kind, "1.2.3");
        assert_eq!(
            hint(InstallKind::Homebrew).unwrap(),
            "brew uninstall tarn && curl -fsSL https://raw.githubusercontent.com/NazarKalytiuk/tarn/main/install.sh | sh"
        );
        assert_eq!(
            hint(InstallKind::Cargo).unwrap(),
            "cargo install --git https://github.com/NazarKalytiuk/tarn --tag v1.2.3 --locked tarn tarn-mcp tarn-lsp"
        );
        assert_eq!(hint(InstallKind::Standalone), None);
    }

    fn tar_gz(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut builder = tar::Builder::new(encoder);
        for (name, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append_data(&mut header, name, *data).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn extract_binaries_reads_all_three_from_tar_gz() {
        let suffix = std::env::consts::EXE_SUFFIX;
        let names: Vec<String> = RELEASE_BINARIES
            .iter()
            .map(|b| format!("{b}{suffix}"))
            .collect();
        let archive = tar_gz(&[
            (names[0].as_str(), b"cli"),
            (names[1].as_str(), b"mcp"),
            (names[2].as_str(), b"lsp"),
            ("README.md", b"ignored"),
        ]);
        let mut got = extract_binaries(&archive, "tarn-linux-amd64.tar.gz").unwrap();
        got.sort();
        let mut want = vec![
            (names[0].clone(), b"cli".to_vec()),
            (names[1].clone(), b"mcp".to_vec()),
            (names[2].clone(), b"lsp".to_vec()),
        ];
        want.sort();
        assert_eq!(got, want);
    }

    #[test]
    fn extract_binaries_reads_zip() {
        let suffix = std::env::consts::EXE_SUFFIX;
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file(format!("tarn{suffix}"), opts).unwrap();
            zip.write_all(b"cli").unwrap();
            zip.start_file("notes.txt", opts).unwrap();
            zip.write_all(b"ignored").unwrap();
            zip.finish().unwrap();
        }
        let got = extract_binaries(buf.get_ref(), "tarn-windows-amd64.zip").unwrap();
        assert_eq!(got, vec![(format!("tarn{suffix}"), b"cli".to_vec())]);
    }

    #[test]
    fn extract_binaries_rejects_corrupt_archive() {
        assert!(extract_binaries(b"not an archive", "tarn-linux-amd64.tar.gz").is_err());
        assert!(extract_binaries(b"not an archive", "tarn-windows-amd64.zip").is_err());
    }

    #[test]
    fn replace_file_overwrites_existing_file_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("tarn");
        fs::write(&dest, b"old").unwrap();
        replace_file(&dest, b"new").unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new");
        assert!(!sibling(&dest, "new").exists());
        assert!(!sibling(&dest, "old").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&dest).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }
    }

    #[test]
    fn replace_file_creates_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("tarn-lsp");
        replace_file(&dest, b"lsp").unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"lsp");
    }

    #[test]
    fn replace_file_reports_unwritable_directory() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("missing-dir").join("tarn");
        let err = replace_file(&dest, b"x").unwrap_err();
        assert!(err.contains("Failed to write"), "{err}");
    }
}
