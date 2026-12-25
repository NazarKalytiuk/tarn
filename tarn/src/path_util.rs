//! Cross-platform path string helpers.

use std::path::{Path, PathBuf};

/// Render `path` with forward-slash separators on every platform.
///
/// Use this for path strings that go into JSON or other machine-readable
/// artifacts, so the artifact bytes are identical between Linux/macOS
/// (which already use `/`) and Windows (where `Path::display()` would
/// emit `\`). Drive letters and UNC prefixes survive — only the separator
/// changes (`C:\foo\bar` → `C:/foo/bar`, `\\srv\sh\f` → `//srv/sh/f`).
pub fn to_forward_slash(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// The one spelling of a file or directory: absolute, without `..` and
/// symbolic links. One that does not exist is only made absolute.
pub fn canonical(path: &Path) -> PathBuf {
    let Ok(canonical) = std::fs::canonicalize(path) else {
        return crate::project::absolute_path(path);
    };
    // Windows answers `\\?\C:\dir`, which few other programs read.
    let text = canonical.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(plain) if !plain.starts_with("UNC") => PathBuf::from(plain),
        _ => canonical,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_is_the_same_for_every_spelling() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("a")).unwrap();
        std::fs::write(dir.path().join("f"), "").unwrap();
        let direct = canonical(&dir.path().join("f"));
        assert_eq!(canonical(&dir.path().join("a/../f")), direct);
        assert!(direct.is_absolute());
        assert!(!direct.to_string_lossy().starts_with(r"\\?\"));
        let missing = dir.path().join("missing");
        assert_eq!(canonical(&missing), missing);
    }

    #[test]
    fn unix_path_passes_through_unchanged() {
        assert_eq!(
            to_forward_slash(&PathBuf::from("/tmp/.tarn/runs/abc/failures.json")),
            "/tmp/.tarn/runs/abc/failures.json"
        );
    }

    #[test]
    fn relative_path_uses_forward_slashes() {
        let raw = format!(".tarn{}runs{}abc{}failures.json", "\\", "\\", "\\");
        let p = PathBuf::from(&raw);
        assert_eq!(to_forward_slash(&p), ".tarn/runs/abc/failures.json");
    }

    #[test]
    fn windows_drive_path_keeps_drive_letter() {
        let p = PathBuf::from("C:\\Users\\runner\\.tarn\\last-run.json");
        assert_eq!(to_forward_slash(&p), "C:/Users/runner/.tarn/last-run.json");
    }
}
