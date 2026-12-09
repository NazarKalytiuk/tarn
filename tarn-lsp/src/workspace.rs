//! Bounded, best-effort cache of every `.tarn.yaml` file in the workspace.
//!
//! L2.2 (`textDocument/references`) is the first feature in `tarn-lsp` that
//! needs to look at files other than the one currently under the cursor: an
//! `{{ env.x }}` reference query has to walk every test file in the workspace
//! and report every interpolation that mentions `env.x`. The data structure
//! that powers that walk lives here.
//!
//! ## Design
//!
//! `WorkspaceIndex` is a *cache*, not a watcher. Every cross-file query
//! (references, rename) first calls [`WorkspaceIndex::refresh`] with the
//! open documents, which brings the cache up to date:
//!
//!   1. The workspace root is walked again, so files created or deleted
//!      since the last query are seen. Listing a tree is cheap; reading
//!      files is not, so a file is read only when it is new or its size
//!      or mtime changed (an edit by another tool, a `git checkout`).
//!   2. A file open in the editor gets the open buffer's text instead —
//!      unsaved edits are what a rename must see.
//!   3. The walk is bounded at [`WORKSPACE_FILE_LIMIT`] files. If we hit
//!      that limit we log a warning to stderr (`eprintln!`) and return the
//!      partial result. The references handler still works — it just may
//!      miss tail entries in pathologically large repositories.
//!
//! There is intentionally **no** filesystem watcher and no background
//! thread: the cost of staying current is paid by the query that needs it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use lsp_types::Uri;
use tarn::outline::{outline_document, Outline};

/// Maximum number of `.tarn.yaml` files [`WorkspaceIndex::refresh`]
/// will walk in a single pass.
///
/// This is a safety net so a stray `node_modules` symlink in a giant
/// monorepo cannot pin a single LSP request. Hitting the cap is rare in
/// practice — even tarn workspaces with hundreds of test files stay well
/// inside it. When the cap is hit we log a warning and continue with the
/// partial result rather than erroring out, because returning *some*
/// references is strictly better than returning none.
pub const WORKSPACE_FILE_LIMIT: usize = 5000;

/// One cached file. Pairs the raw source text with the best-effort
/// outline so callers that need either one don't have to re-parse.
///
/// `mtime` and `len` say whether the file changed on disk since it was
/// read, so [`WorkspaceIndex::refresh`] re-reads only files that did.
#[derive(Debug, Clone)]
pub struct CachedFile {
    /// Raw UTF-8 source text of the file.
    pub source: String,
    /// Outline produced by [`tarn::outline::outline_document`]. May be
    /// `None` when the file does not parse — that branch is still cached
    /// so we don't repeatedly retry a broken file inside a single query.
    pub outline: Option<Outline>,
    /// Filesystem mtime at the time we read the file. Best-effort —
    /// platforms that fail to report mtime fall back to `UNIX_EPOCH`.
    /// `None` for text that came from an open buffer.
    pub mtime: Option<SystemTime>,
    /// File size in bytes when read from disk, checked with `mtime` to
    /// tell whether the file changed (mtime alone can be too coarse).
    /// `None` for text that came from an open buffer.
    pub len: Option<u64>,
}

/// Errors the workspace walker can surface to its caller.
///
/// Today there is exactly one variant — the walker treats per-file
/// failures as warnings logged to stderr rather than errors, so the only
/// thing that can fail the entire scan is a missing or unreadable root.
#[derive(Debug)]
pub enum WorkspaceError {
    /// The configured workspace root could not be opened (missing,
    /// permission denied, not a directory, …).
    RootUnreadable(PathBuf, std::io::Error),
}

impl std::fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WorkspaceError::RootUnreadable(path, err) => {
                write!(f, "workspace root unreadable {}: {}", path.display(), err)
            }
        }
    }
}

impl std::error::Error for WorkspaceError {}

/// Bounded cache of every `.tarn.yaml` file in the workspace, kept
/// current by [`WorkspaceIndex::refresh`]. Tests construct an index,
/// call `refresh` against a `tempfile::TempDir`, and then assert against
/// `iter()` / `get()`.
#[derive(Debug, Default)]
pub struct WorkspaceIndex {
    /// Configured workspace root, if the LSP client provided one. When
    /// `None`, [`WorkspaceIndex::refresh`] indexes only open documents and the
    /// references feature degrades gracefully to single-file behaviour.
    root: Option<Uri>,
    /// Per-URL cache populated by [`WorkspaceIndex::refresh`].
    cache: HashMap<Uri, CachedFile>,
}

impl WorkspaceIndex {
    /// Build an empty index. The root is set later via
    /// [`WorkspaceIndex::set_root`] once the server has the
    /// `InitializeParams::root_uri`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Construct an index already pinned to a workspace root. Used by
    /// tests that need to skip the bootstrap-style two-step setup.
    pub fn with_root(root: Uri) -> Self {
        Self {
            root: Some(root),
            ..Self::default()
        }
    }

    /// Replace the workspace root and forget the old tree; the next
    /// [`WorkspaceIndex::refresh`] walks the new one.
    pub fn set_root(&mut self, root: Option<Uri>) {
        self.root = root;
        self.cache.clear();
    }

    /// Workspace root URL the index was configured with, if any.
    pub fn root(&self) -> Option<&Uri> {
        self.root.as_ref()
    }

    /// Drop the cached entry for `uri`.
    ///
    /// Called from the server's `didChange` / `didSave` / `didClose`
    /// notification handlers; the next [`WorkspaceIndex::refresh`] takes
    /// the file's text again, from the open buffer or from disk.
    pub fn invalidate(&mut self, uri: &Uri) {
        self.cache.remove(uri);
    }

    /// Look up a cached file by URL.
    pub fn get(&self, uri: &Uri) -> Option<&CachedFile> {
        self.cache.get(uri)
    }

    /// Iterate every cached `(Uri, CachedFile)` pair in arbitrary order.
    pub fn iter(&self) -> impl Iterator<Item = (&Uri, &CachedFile)> {
        self.cache.iter()
    }

    /// Number of files currently in the cache.
    pub fn len(&self) -> usize {
        self.cache.len()
    }

    /// `true` when the cache is empty.
    pub fn is_empty(&self) -> bool {
        self.cache.is_empty()
    }

    /// Insert (or replace) a cached file from already-loaded source text.
    ///
    /// Used by the references handler to splice in the freshest copy of
    /// an open buffer before walking the cache. The mtime field falls
    /// back to "now" because we are not reading from disk.
    pub fn insert_from_source(&mut self, uri: Uri, source: String) {
        let outline = outline_document(&crate::uri::to_path_lossy(&uri), &source);
        self.cache.insert(
            uri,
            CachedFile {
                source,
                outline,
                mtime: None,
                len: None,
            },
        );
    }

    /// Bring the cache up to date with the workspace and `open`, the
    /// documents open in the editor (URL and buffer text): every
    /// `.tarn.yaml` under the root, walked again so new and deleted files
    /// are seen, with an open file's buffer text and every other file's
    /// text on disk (read again only when its size or mtime changed).
    /// Open `.tarn.yaml` documents outside the root are included too.
    ///
    /// Without a root (single-file mode) or with a non-`file://` root,
    /// only the open documents are indexed. A root that does not exist
    /// is [`WorkspaceError::RootUnreadable`]; one unreadable file is a
    /// warning on stderr.
    pub fn refresh<'a>(
        &mut self,
        open: impl IntoIterator<Item = (&'a Uri, &'a str)>,
    ) -> Result<(), WorkspaceError> {
        let open: HashMap<&Uri, &str> = open
            .into_iter()
            .filter(|(url, _)| {
                crate::uri::to_file_path(url).is_some_and(|path| is_tarn_yaml(&path))
            })
            .collect();
        let mut keep: std::collections::HashSet<Uri> =
            open.keys().map(|url| (*url).clone()).collect();

        if let Some(root_path) = self.root.as_ref().and_then(crate::uri::to_file_path) {
            if !root_path.exists() {
                return Err(WorkspaceError::RootUnreadable(
                    root_path.clone(),
                    std::io::Error::new(std::io::ErrorKind::NotFound, "workspace root not found"),
                ));
            }
            let mut visited = 0usize;
            let mut hit_cap = false;
            walk_dir(&root_path, &mut |path| {
                if visited >= WORKSPACE_FILE_LIMIT {
                    hit_cap = true;
                    return false;
                }
                if !is_tarn_yaml(path) {
                    return true;
                }
                visited += 1;
                let Some(url) = crate::uri::from_file_path(path) else {
                    return true;
                };
                keep.insert(url.clone());
                if open.contains_key(&url) {
                    return true;
                }
                let on_disk = std::fs::metadata(path)
                    .ok()
                    .map(|m| (m.modified().ok(), m.len()));
                let unchanged = matches!(
                    (self.cache.get(&url), on_disk),
                    (Some(cached), Some((mtime, len)))
                        if cached.mtime.is_some() && cached.mtime == mtime && cached.len == Some(len)
                );
                if unchanged {
                    return true;
                }
                // Per-file failures are warnings, never errors. The walker
                // continues so one unreadable file does not break references
                // for the rest of the workspace.
                match read_and_cache(path) {
                    Ok((url, cached)) => {
                        self.cache.insert(url, cached);
                    }
                    Err(err) => {
                        eprintln!(
                            "tarn-lsp: failed to read {} for workspace index: {}",
                            path.display(),
                            err
                        );
                    }
                }
                true
            });
            if hit_cap {
                eprintln!(
                    "tarn-lsp: workspace walk stopped at {} files; references may be incomplete",
                    WORKSPACE_FILE_LIMIT
                );
            }
        }

        for (url, text) in open {
            let current = self
                .cache
                .get(url)
                .is_some_and(|cached| cached.mtime.is_none() && cached.source == text);
            if !current {
                self.insert_from_source(url.clone(), text.to_owned());
            }
        }
        self.cache.retain(|url, _| keep.contains(url));
        Ok(())
    }
}

/// Recursive directory walker.
///
/// Calls `visit` once per *file* (not directory). The closure returns
/// `false` to abort the walk early — used by [`WorkspaceIndex::refresh`]
/// to stop scanning once it has hit the file cap.
fn walk_dir(root: &Path, visit: &mut dyn FnMut(&Path) -> bool) {
    // Use std::fs::read_dir directly so the implementation has zero
    // unconditional dependencies on `walkdir`. The recursion is bounded
    // by the directory hierarchy itself plus the explicit file cap; we
    // do not protect against pathological symlink loops because Tarn
    // workspaces in practice live inside ordinary git checkouts.
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            // Skip the usual heavy directories so a workspace walk does
            // not get derailed by a transitive `node_modules` or
            // `target` checkout. We could push these into a configurable
            // ignore list later, but the obvious offenders cover 99% of
            // real workspaces.
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if matches!(
                    name,
                    "node_modules" | "target" | ".git" | ".svn" | "dist" | "build"
                ) {
                    continue;
                }
            }
            walk_dir(&path, visit);
        } else if file_type.is_file() && !visit(&path) {
            // Visitor asked us to stop the walk.
            return;
        }
    }
}

/// `true` when `path` looks like a Tarn test file: ends in `.tarn.yaml`
/// or `.tarn.yml`. The double-extension check matches the file pattern
/// the rest of the LSP advertises (`*.tarn.yaml`).
fn is_tarn_yaml(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    tarn::runner::is_test_file_name(name)
}

/// Read a file from disk, parse its outline, and pair it with a
/// freshly-derived `Uri`.
fn read_and_cache(path: &Path) -> std::io::Result<(Uri, CachedFile)> {
    let metadata = std::fs::metadata(path)?;
    let source = std::fs::read_to_string(path)?;
    let mtime = metadata.modified().ok();
    let len = Some(metadata.len());
    let outline = outline_document(path, &source);
    let url = crate::uri::from_file_path(path).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("path not convertible to file:// url: {}", path.display()),
        )
    })?;
    Ok((
        url,
        CachedFile {
            source,
            outline,
            mtime,
            len,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn write(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(&path, body).expect("write file");
        path
    }

    fn root_url(dir: &TempDir) -> Uri {
        crate::uri::from_directory_path(dir.path()).expect("dir url")
    }

    const FIXTURE_A: &str = "name: a\nsteps:\n  - name: ping\n    request:\n      method: GET\n      url: \"{{ env.base_url }}/a\"\n";
    const FIXTURE_B: &str = "name: b\nsteps:\n  - name: ping\n    request:\n      method: GET\n      url: \"{{ env.base_url }}/b\"\n";

    #[test]
    fn refresh_with_no_root_is_a_noop() {
        let mut idx = WorkspaceIndex::new();
        scan(&mut idx).expect("refresh");
        assert!(idx.is_empty());
    }

    #[test]
    fn refresh_caches_every_tarn_yaml_in_root() {
        let dir = TempDir::new().unwrap();
        write(dir.path(), "alpha.tarn.yaml", FIXTURE_A);
        write(dir.path(), "beta.tarn.yaml", FIXTURE_B);
        // A non-tarn file should be ignored.
        write(dir.path(), "ignore.txt", "not a tarn file");

        let mut idx = WorkspaceIndex::with_root(root_url(&dir));
        scan(&mut idx).expect("refresh");
        assert_eq!(idx.len(), 2);
    }

    #[test]
    fn refresh_recurses_into_subdirectories() {
        let dir = TempDir::new().unwrap();
        write(dir.path(), "top.tarn.yaml", FIXTURE_A);
        write(dir.path(), "nested/inner.tarn.yaml", FIXTURE_B);

        let mut idx = WorkspaceIndex::with_root(root_url(&dir));
        scan(&mut idx).expect("refresh");
        assert_eq!(idx.len(), 2);
    }

    #[test]
    fn refresh_skips_node_modules_and_target() {
        let dir = TempDir::new().unwrap();
        write(dir.path(), "real.tarn.yaml", FIXTURE_A);
        write(dir.path(), "node_modules/lib.tarn.yaml", FIXTURE_B);
        write(dir.path(), "target/release/x.tarn.yaml", FIXTURE_B);

        let mut idx = WorkspaceIndex::with_root(root_url(&dir));
        scan(&mut idx).expect("refresh");
        assert_eq!(idx.len(), 1);
    }

    /// `refresh` with no open documents.
    fn scan(idx: &mut WorkspaceIndex) -> Result<(), WorkspaceError> {
        idx.refresh(std::iter::empty())
    }

    #[test]
    fn refresh_sees_files_created_and_deleted_since_the_last_one() {
        let dir = TempDir::new().unwrap();
        write(dir.path(), "alpha.tarn.yaml", FIXTURE_A);
        let mut idx = WorkspaceIndex::with_root(root_url(&dir));
        scan(&mut idx).unwrap();
        assert_eq!(idx.len(), 1);

        let beta = write(dir.path(), "beta.tarn.yaml", FIXTURE_B);
        scan(&mut idx).unwrap();
        assert_eq!(idx.len(), 2, "a file created after the first walk");

        fs::remove_file(&beta).unwrap();
        scan(&mut idx).unwrap();
        assert_eq!(idx.len(), 1, "a deleted file leaves the index");
        assert!(idx
            .get(&crate::uri::from_file_path(&beta).unwrap())
            .is_none());
    }

    #[test]
    fn refresh_rereads_a_file_changed_on_disk() {
        let dir = TempDir::new().unwrap();
        let alpha = write(dir.path(), "alpha.tarn.yaml", FIXTURE_A);
        let url = crate::uri::from_file_path(&alpha).unwrap();
        let mut idx = WorkspaceIndex::with_root(root_url(&dir));
        scan(&mut idx).unwrap();
        assert_eq!(idx.get(&url).unwrap().source, FIXTURE_A);

        // A different length is a change even when the mtime is not
        // (coarse filesystem clocks).
        let changed = format!("{FIXTURE_A}# edited elsewhere\n");
        fs::write(&alpha, &changed).unwrap();
        scan(&mut idx).unwrap();
        assert_eq!(idx.get(&url).unwrap().source, changed);
    }

    #[test]
    fn refresh_keeps_an_unchanged_file_without_rereading_it() {
        let dir = TempDir::new().unwrap();
        let alpha = write(dir.path(), "alpha.tarn.yaml", FIXTURE_A);
        let url = crate::uri::from_file_path(&alpha).unwrap();
        let mut idx = WorkspaceIndex::with_root(root_url(&dir));
        scan(&mut idx).unwrap();
        // Doctor the cached text: if refresh re-read the unchanged file,
        // the marker would be gone.
        idx.cache.get_mut(&url).unwrap().source = "marker".to_owned();
        scan(&mut idx).unwrap();
        assert_eq!(idx.get(&url).unwrap().source, "marker");
    }

    #[test]
    fn an_open_buffer_wins_over_its_file_until_it_is_closed() {
        let dir = TempDir::new().unwrap();
        let alpha = write(dir.path(), "alpha.tarn.yaml", FIXTURE_A);
        let url = crate::uri::from_file_path(&alpha).unwrap();
        let mut idx = WorkspaceIndex::with_root(root_url(&dir));
        let unsaved = "name: unsaved\nsteps: []\n";
        idx.refresh([(&url, unsaved)]).unwrap();
        assert_eq!(idx.get(&url).unwrap().source, unsaved);
        assert!(idx.get(&url).unwrap().outline.is_some());

        // Closed without saving: the file on disk again.
        scan(&mut idx).unwrap();
        assert_eq!(idx.get(&url).unwrap().source, FIXTURE_A);
    }

    #[test]
    fn open_tarn_documents_outside_the_root_are_indexed_others_are_not() {
        let root = TempDir::new().unwrap();
        let elsewhere = TempDir::new().unwrap();
        let outside = crate::uri::from_file_path(elsewhere.path().join("o.tarn.yaml")).unwrap();
        let not_tarn = crate::uri::from_file_path(elsewhere.path().join("notes.yaml")).unwrap();
        let untitled = "untitled:Untitled-1".parse::<Uri>().unwrap();
        let mut idx = WorkspaceIndex::with_root(root_url(&root));
        idx.refresh([
            (&outside, FIXTURE_A),
            (&not_tarn, FIXTURE_B),
            (&untitled, FIXTURE_B),
        ])
        .unwrap();
        assert_eq!(idx.len(), 1);
        assert_eq!(idx.get(&outside).unwrap().source, FIXTURE_A);

        scan(&mut idx).unwrap();
        assert!(idx.is_empty(), "closed, it is not in the workspace");
    }

    #[test]
    fn without_a_root_only_open_documents_are_indexed() {
        let dir = TempDir::new().unwrap();
        let url = crate::uri::from_file_path(dir.path().join("a.tarn.yaml")).unwrap();
        let mut idx = WorkspaceIndex::new();
        idx.refresh([(&url, FIXTURE_A)]).unwrap();
        assert_eq!(idx.len(), 1);
    }

    #[test]
    fn invalidate_drops_one_entry_without_clearing_others() {
        let dir = TempDir::new().unwrap();
        let alpha = write(dir.path(), "alpha.tarn.yaml", FIXTURE_A);
        write(dir.path(), "beta.tarn.yaml", FIXTURE_B);

        let mut idx = WorkspaceIndex::with_root(root_url(&dir));
        scan(&mut idx).unwrap();
        assert_eq!(idx.len(), 2);

        let alpha_url = crate::uri::from_file_path(&alpha).unwrap();
        idx.invalidate(&alpha_url);
        assert_eq!(idx.len(), 1);
        assert!(idx.get(&alpha_url).is_none());
    }

    #[test]
    fn insert_from_source_overwrites_cached_entry() {
        let dir = TempDir::new().unwrap();
        let alpha = write(dir.path(), "alpha.tarn.yaml", FIXTURE_A);

        let mut idx = WorkspaceIndex::with_root(root_url(&dir));
        scan(&mut idx).unwrap();
        let alpha_url = crate::uri::from_file_path(&alpha).unwrap();

        let new_source = "name: a-overridden\nsteps: []\n".to_owned();
        idx.insert_from_source(alpha_url.clone(), new_source.clone());

        let cached = idx.get(&alpha_url).expect("cached entry");
        assert_eq!(cached.source, new_source);
    }

    #[test]
    fn missing_root_returns_error() {
        // Build the URL from a platform-valid absolute path that is
        // guaranteed not to exist. A hard-coded `/this/path/...` works
        // on Unix but `Uri::from_directory_path` rejects it on Windows
        // (no drive letter), which makes `unwrap()` panic before the
        // function under test even runs.
        let nonexistent = std::env::temp_dir()
            .join("tarn-lsp-tests-missing-root-d8a3c1e7")
            .join("does-not-exist");
        let bogus = crate::uri::from_directory_path(&nonexistent).expect("path is absolute");
        let mut idx = WorkspaceIndex::with_root(bogus);
        let result = scan(&mut idx);
        assert!(matches!(result, Err(WorkspaceError::RootUnreadable(_, _))));
    }

    #[test]
    fn set_root_clears_existing_cache() {
        let dir1 = TempDir::new().unwrap();
        write(dir1.path(), "x.tarn.yaml", FIXTURE_A);
        let dir2 = TempDir::new().unwrap();

        let mut idx = WorkspaceIndex::with_root(root_url(&dir1));
        scan(&mut idx).unwrap();
        assert_eq!(idx.len(), 1);

        idx.set_root(Some(root_url(&dir2)));
        assert_eq!(idx.len(), 0);
        scan(&mut idx).unwrap();
        assert_eq!(idx.len(), 0);
    }
}
