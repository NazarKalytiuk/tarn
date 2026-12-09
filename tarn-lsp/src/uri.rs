//! Conversions between LSP [`Uri`]s and file paths.
//!
//! `lsp_types::Uri` (a `fluent_uri` URI) has no notion of file paths, so
//! the conversions go through the `url` crate, which implements the
//! `file:` scheme rules for every platform (Windows drive letters, UNC
//! hosts, percent-encoding). Keep every URI <-> path conversion here so
//! the whole server agrees on them.

use std::path::{Path, PathBuf};

pub use lsp_types::Uri;

/// The file a `file:` URI names. `None` for other schemes (`untitled:`,
/// `vscode-remote:`, …) and for `file:` URIs that name no local path.
pub fn to_file_path(uri: &Uri) -> Option<PathBuf> {
    url::Url::parse(uri.as_str()).ok()?.to_file_path().ok()
}

/// The path to show for, or key a lookup by, a document: its file path,
/// or the URI's path component when it names no local file.
pub fn to_path_lossy(uri: &Uri) -> PathBuf {
    to_file_path(uri).unwrap_or_else(|| PathBuf::from(uri.path().as_str()))
}

/// [`to_path_lossy`] as a string, for messages and labels.
pub fn display_path(uri: &Uri) -> String {
    to_path_lossy(uri).display().to_string()
}

/// The `file:` URI of an absolute path. `None` for a relative path.
pub fn from_file_path(path: impl AsRef<Path>) -> Option<Uri> {
    parse_url(url::Url::from_file_path(path).ok()?)
}

/// The `file:` URI of an absolute directory path, with the trailing `/`
/// that lets relative references resolve inside it.
pub fn from_directory_path(path: impl AsRef<Path>) -> Option<Uri> {
    parse_url(url::Url::from_directory_path(path).ok()?)
}

/// The URI of a file a tarn report names: absolute, or relative to the
/// current directory.
pub fn from_report_path(path: &str) -> Option<Uri> {
    let path = Path::new(path);
    if path.is_absolute() {
        return from_file_path(path);
    }
    from_file_path(std::env::current_dir().ok()?.join(path))
}

/// A `file` argument from a client: a `file:` URI or a plain path.
pub fn file_arg_to_path(raw: &str) -> PathBuf {
    url::Url::parse(raw)
        .ok()
        .and_then(|url| url.to_file_path().ok())
        .unwrap_or_else(|| PathBuf::from(raw))
}

fn parse_url(url: url::Url) -> Option<Uri> {
    url.as_str().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn absolute(path: &str) -> PathBuf {
        std::env::current_dir()
            .unwrap()
            .ancestors()
            .last()
            .unwrap()
            .join(path)
    }

    #[test]
    fn file_path_round_trips_through_a_uri() {
        let path = absolute("work/api tests/users.tarn.yaml");
        let uri = from_file_path(&path).unwrap();
        assert!(uri.as_str().starts_with("file:///"), "{}", uri.as_str());
        assert!(uri.as_str().ends_with("/work/api%20tests/users.tarn.yaml"));
        assert_eq!(to_file_path(&uri), Some(path));
    }

    #[test]
    fn relative_path_has_no_file_uri() {
        assert_eq!(from_file_path(Path::new("users.tarn.yaml")), None);
    }

    #[test]
    fn directory_uri_ends_with_a_slash() {
        let uri = from_directory_path(absolute("work")).unwrap();
        assert!(uri.as_str().ends_with("/work/"), "{}", uri.as_str());
    }

    #[test]
    fn non_file_uri_has_no_file_path_but_a_lossy_one() {
        let uri: Uri = "untitled:Untitled-1".parse().unwrap();
        assert_eq!(to_file_path(&uri), None);
        assert_eq!(to_path_lossy(&uri), PathBuf::from("Untitled-1"));
        assert_eq!(display_path(&uri), "Untitled-1");
    }

    #[test]
    fn report_path_resolves_against_the_current_directory() {
        let uri = from_report_path("tests/users.tarn.yaml").unwrap();
        assert_eq!(
            to_file_path(&uri),
            Some(
                std::env::current_dir()
                    .unwrap()
                    .join("tests/users.tarn.yaml")
            )
        );
        let absolute_path = absolute("srv/users.tarn.yaml");
        let uri = from_report_path(absolute_path.to_str().unwrap()).unwrap();
        assert_eq!(to_file_path(&uri), Some(absolute_path));
    }

    #[test]
    fn file_arg_accepts_a_uri_or_a_plain_path() {
        let path = absolute("work/users.tarn.yaml");
        let uri = from_file_path(&path).unwrap();
        assert_eq!(file_arg_to_path(uri.as_str()), path);
        assert_eq!(
            file_arg_to_path("tests/users.tarn.yaml"),
            PathBuf::from("tests/users.tarn.yaml")
        );
    }
}
