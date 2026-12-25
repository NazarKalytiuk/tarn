use std::fs;
use zed_extension_api::{
    self as zed,
    http_client::{HttpMethod, HttpRequest, RedirectPolicy},
    serde_json,
    settings::LspSettings,
    Architecture, Command, DownloadedFileType, Extension, LanguageServerId,
    LanguageServerInstallationStatus, Os, Result, Worktree,
};

const GITHUB_REPO: &str = "NazarKalytiuk/tarn";
const SERVER_BINARY: &str = "tarn-lsp";

struct TarnExtension {
    cached_binary_path: Option<String>,
}

impl TarnExtension {
    fn resolve_binary(
        &mut self,
        server_id: &LanguageServerId,
        worktree: &Worktree,
    ) -> Result<String> {
        let settings = LspSettings::for_worktree(server_id.as_ref(), worktree).ok();
        if let Some(path) = settings
            .as_ref()
            .and_then(|s| s.binary.as_ref())
            .and_then(|b| b.path.clone())
        {
            return Ok(path);
        }

        if let Some(path) = worktree.which(SERVER_BINARY) {
            return Ok(path);
        }

        if let Some(path) = &self.cached_binary_path {
            if fs::metadata(path).is_ok_and(|stat| stat.is_file()) {
                return Ok(path.clone());
            }
        }

        self.download_from_github(server_id)
    }

    fn download_from_github(&mut self, server_id: &LanguageServerId) -> Result<String> {
        zed::set_language_server_installation_status(
            server_id,
            &LanguageServerInstallationStatus::CheckingForUpdate,
        );

        let release = zed::github_release_by_tag_name(GITHUB_REPO, &latest_cli_tag()?)?;

        let (platform, arch) = zed::current_platform();
        let (asset_name, archive_type) = asset_for(platform, arch)?;

        let asset = release
            .assets
            .iter()
            .find(|a| a.name == asset_name)
            .ok_or_else(|| {
                format!(
                    "tarn-lsp: no release asset named '{asset_name}' in {}",
                    release.version
                )
            })?;

        let version_dir = format!("tarn-lsp-{}", release.version);
        let binary_name = match platform {
            Os::Windows => "tarn-lsp.exe",
            _ => "tarn-lsp",
        };
        let binary_path = format!("{version_dir}/{binary_name}");

        if !fs::metadata(&binary_path).is_ok_and(|stat| stat.is_file()) {
            zed::set_language_server_installation_status(
                server_id,
                &LanguageServerInstallationStatus::Downloading,
            );

            zed::download_file(&asset.download_url, &version_dir, archive_type)
                .map_err(|e| format!("tarn-lsp: failed to download {}: {e}", asset.download_url))?;

            zed::make_file_executable(&binary_path).ok();

            if let Ok(entries) = fs::read_dir(".") {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let keep = name
                        .to_str()
                        .is_some_and(|n| n == version_dir || !n.starts_with("tarn-lsp-"));
                    if !keep {
                        fs::remove_dir_all(entry.path()).ok();
                    }
                }
            }
        }

        self.cached_binary_path = Some(binary_path.clone());
        Ok(binary_path)
    }
}

impl Extension for TarnExtension {
    fn new() -> Self {
        Self {
            cached_binary_path: None,
        }
    }

    fn language_server_command(
        &mut self,
        server_id: &LanguageServerId,
        worktree: &Worktree,
    ) -> Result<Command> {
        let settings = LspSettings::for_worktree(server_id.as_ref(), worktree).ok();
        let args = settings
            .as_ref()
            .and_then(|s| s.binary.as_ref())
            .and_then(|b| b.arguments.clone())
            .unwrap_or_default();

        Ok(Command {
            command: self.resolve_binary(server_id, worktree)?,
            args,
            env: Default::default(),
        })
    }

    fn language_server_workspace_configuration(
        &mut self,
        server_id: &LanguageServerId,
        worktree: &Worktree,
    ) -> Result<Option<serde_json::Value>> {
        let settings = LspSettings::for_worktree(server_id.as_ref(), worktree)
            .ok()
            .and_then(|s| s.settings.clone());

        Ok(settings.map(|s| serde_json::json!({ "tarn": s })))
    }
}

/// The tag of the latest CLI release, read from the redirect of
/// `github.com/<repo>/releases/latest` as `install.sh` does.
///
/// `zed::latest_github_release` cannot be used: it takes the newest
/// release created, and a Tarn Studio release (`studio-v*`, no `tarn-lsp`
/// in its assets) is newer than the CLI release it follows. Studio
/// releases are published with `--latest=false`, so `releases/latest`
/// stays on a CLI release.
fn latest_cli_tag() -> Result<String> {
    let url = format!("https://github.com/{GITHUB_REPO}/releases/latest");
    let response = HttpRequest::builder()
        .method(HttpMethod::Get)
        .url(url.as_str())
        .redirect_policy(RedirectPolicy::NoFollow)
        .build()?
        .fetch()
        .map_err(|e| format!("tarn-lsp: failed to fetch {url}: {e}"))?;
    let location = response
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("location"))
        .map(|(_, value)| value.as_str())
        .ok_or_else(|| format!("tarn-lsp: {url} did not redirect to a release"))?;
    cli_tag_from_location(location)
}

/// `https://github.com/<repo>/releases/tag/v0.14.1` -> `v0.14.1`; any tag
/// that is not `v<digit>…` (a Studio or Zed tag) is an error.
fn cli_tag_from_location(location: &str) -> Result<String> {
    let tag = location
        .rsplit_once("/releases/tag/")
        .map(|(_, tag)| tag)
        .ok_or_else(|| format!("tarn-lsp: '{location}' is not a release page"))?;
    let is_cli_tag = tag
        .strip_prefix('v')
        .and_then(|rest| rest.chars().next())
        .is_some_and(|c| c.is_ascii_digit());
    if is_cli_tag {
        Ok(tag.to_string())
    } else {
        Err(format!(
            "tarn-lsp: the latest release, '{tag}', is not a Tarn CLI release (v<version>)"
        ))
    }
}

fn asset_for(platform: Os, arch: Architecture) -> Result<(String, DownloadedFileType)> {
    let (os_slug, arch_slug, ext, archive) = match (platform, arch) {
        (Os::Linux, Architecture::X8664) => {
            ("linux", "amd64", "tar.gz", DownloadedFileType::GzipTar)
        }
        (Os::Linux, Architecture::Aarch64) => {
            ("linux", "arm64", "tar.gz", DownloadedFileType::GzipTar)
        }
        (Os::Mac, Architecture::X8664) => {
            ("darwin", "amd64", "tar.gz", DownloadedFileType::GzipTar)
        }
        (Os::Mac, Architecture::Aarch64) => {
            ("darwin", "arm64", "tar.gz", DownloadedFileType::GzipTar)
        }
        (Os::Windows, Architecture::X8664) => ("windows", "amd64", "zip", DownloadedFileType::Zip),
        (os, arch) => {
            return Err(format!(
                "tarn-lsp: unsupported platform {os:?}/{arch:?} — install `tarn-lsp` manually (cargo install --git https://github.com/NazarKalytiuk/tarn --locked tarn-lsp) and set lsp.tarn-lsp.binary.path"
            ));
        }
    };

    Ok((format!("tarn-{os_slug}-{arch_slug}.{ext}"), archive))
}

zed::register_extension!(TarnExtension);

#[cfg(test)]
mod tests {
    use super::cli_tag_from_location;

    #[test]
    fn reads_the_cli_tag_from_the_redirect() {
        assert_eq!(
            cli_tag_from_location("https://github.com/NazarKalytiuk/tarn/releases/tag/v0.14.1"),
            Ok("v0.14.1".to_string())
        );
    }

    #[test]
    fn rejects_tags_that_are_not_cli_releases() {
        for tag in ["studio-v0.1.0", "zed-v0.1.0", "v", "vnext"] {
            let location = format!("https://github.com/NazarKalytiuk/tarn/releases/tag/{tag}");
            let err = cli_tag_from_location(&location).unwrap_err();
            assert!(err.contains(&format!("'{tag}'")), "{err}");
        }
    }

    #[test]
    fn rejects_a_redirect_that_is_not_a_release_page() {
        // With no release at all, releases/latest redirects to the list.
        let err =
            cli_tag_from_location("https://github.com/NazarKalytiuk/tarn/releases").unwrap_err();
        assert!(err.contains("is not a release page"), "{err}");
    }
}
