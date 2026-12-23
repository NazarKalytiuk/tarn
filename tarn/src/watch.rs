use notify::event::{AccessKind, AccessMode};
use notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

/// Run in watch mode: execute, then re-execute on file changes.
///
/// `discover` lists the test files to watch; it is called again when a
/// test file appears or disappears, so new files are picked up and
/// run (when it fails, the list stays as it was). `run_fn` runs the
/// files it is given and returns the exit code.
pub fn run_watch_loop(
    files: &[String],
    discover: impl Fn() -> Result<Vec<String>, String>,
    run_fn: impl Fn(&[String]) -> i32,
) -> ! {
    let mut state = WatchState::new(files.to_vec());

    // Initial run
    clear_screen();
    run_fn(&state.files);

    let (tx, rx) = mpsc::channel();
    let mut watcher =
        RecommendedWatcher::new(tx, Config::default()).expect("Failed to create file watcher");
    let mut watched_dirs = HashSet::new();
    watch_directories(&mut watcher, &mut watched_dirs, &state);
    // Also watch cwd for env/config files
    let _ = watcher.watch(Path::new("."), RecursiveMode::NonRecursive);

    eprintln!("\n  Watching for changes... (Ctrl+C to stop)\n");

    // A save often arrives as several events; wait until they stop for
    // this long, then run once for all of them.
    let quiet_period = Duration::from_millis(300);

    loop {
        let Ok(first) = rx.recv() else {
            std::process::exit(3);
        };
        let mut targets: Vec<String> = Vec::new();
        let mut take = |event: notify::Result<notify::Event>| match event {
            Ok(event) if !changes_content(&event.kind) => {}
            Ok(event) => {
                let changed_paths: Vec<PathBuf> = event
                    .paths
                    .into_iter()
                    .filter_map(|path| canonical_or_original(&path))
                    .collect();
                for target in state.apply(&changed_paths, &discover) {
                    if !targets.contains(&target) {
                        targets.push(target);
                    }
                }
            }
            Err(e) => eprintln!("Watch error: {}", e),
        };
        take(first);
        while let Ok(event) = rx.recv_timeout(quiet_period) {
            take(event);
        }
        // Files dropped by a later event in the burst are not run.
        targets.retain(|target| state.files.contains(target));
        if targets.is_empty() {
            continue;
        }
        clear_screen();
        run_fn(&targets);
        state.refresh_dependencies();
        watch_directories(&mut watcher, &mut watched_dirs, &state);
        eprintln!("\n  Watching for changes... (Ctrl+C to stop)\n");
    }
}

/// The files being watched and what each one reads.
struct WatchState {
    files: Vec<String>,
    dependencies: HashMap<String, HashSet<PathBuf>>,
}

impl WatchState {
    fn new(files: Vec<String>) -> Self {
        let mut state = Self {
            files,
            dependencies: HashMap::new(),
        };
        state.refresh_dependencies();
        state
    }

    fn refresh_dependencies(&mut self) {
        self.dependencies = self
            .files
            .iter()
            .map(|file| (file.clone(), file_dependencies(Path::new(file))))
            .collect();
    }

    /// Take in a change and return the files to run again. A change to
    /// a test file path the watch does not know (a new or moved file),
    /// or a watched file that is gone, lists the files again: new ones
    /// run, gone ones are dropped.
    fn apply(
        &mut self,
        changed: &[PathBuf],
        discover: &impl Fn() -> Result<Vec<String>, String>,
    ) -> Vec<String> {
        let mut targets = rerun_targets(changed, &self.files, &self.dependencies);
        let unknown_test_file = changed
            .iter()
            .any(|path| is_test_file(path) && !self.files.iter().any(|file| same_file(file, path)));
        let vanished = self.files.iter().any(|file| !Path::new(file).exists());
        if !(unknown_test_file || vanished) {
            return targets;
        }
        match discover() {
            Ok(found) => {
                for file in &found {
                    if !self.files.contains(file) && !targets.contains(file) {
                        targets.push(file.clone());
                    }
                }
                targets.retain(|target| found.contains(target));
                self.files = found;
                self.refresh_dependencies();
            }
            Err(e) => eprintln!("Watch: could not list the test files again: {}", e),
        }
        targets
    }
}

/// Files a test file reads besides itself: its `include:` and `cases:`
/// files, and the `body_file:`, multipart and `bench.data` files of its
/// steps (resolved from the file's directory, as the runner does). Paths
/// built from templates are left out.
fn file_dependencies(file: &Path) -> HashSet<PathBuf> {
    let mut dependencies: HashSet<PathBuf> = crate::parser::load_dependencies(file)
        .map(|deps| deps.into_iter().collect())
        .unwrap_or_default();
    let Ok(test_file) = crate::parser::parse_file(file) else {
        return dependencies;
    };
    let base_dir = file.parent().unwrap_or(Path::new("."));
    let steps: Vec<&crate::model::Step> = crate::lint::walk_steps(&test_file, "")
        .into_iter()
        .map(|(_, step)| step)
        .collect();
    let requests = steps.iter().filter_map(|step| step.request.as_ref());
    let request_files = requests.flat_map(|request| {
        let multipart_files = request.multipart.iter().flat_map(|m| &m.files);
        request
            .body_file
            .iter()
            .chain(multipart_files.map(|f| &f.path))
    });
    let data_files = steps
        .iter()
        .filter_map(|step| step.bench.as_ref())
        .chain(test_file.defaults.iter().filter_map(|d| d.bench.as_ref()))
        .filter_map(|bench| bench.data.as_ref())
        .map(|data| &data.file);
    for path in request_files
        .chain(data_files)
        .filter(|path| !path.contains("{{"))
    {
        if let Some(resolved) = canonical_or_original(&base_dir.join(path)) {
            dependencies.insert(resolved);
        }
    }
    dependencies
}

fn watch_directories(
    watcher: &mut RecommendedWatcher,
    watched: &mut HashSet<PathBuf>,
    state: &WatchState,
) {
    let dependency_dirs = state
        .dependencies
        .values()
        .flatten()
        .filter_map(|dependency| dependency.parent().map(Path::to_path_buf));
    let file_dirs = state
        .files
        .iter()
        .filter_map(|file| Path::new(file).parent().map(Path::to_path_buf));
    let dirs: BTreeSet<PathBuf> = file_dirs.chain(dependency_dirs).collect();
    for dir in dirs {
        if watched.insert(dir.clone()) {
            let _ = watcher.watch(&dir, RecursiveMode::Recursive);
        }
    }
}

fn rerun_targets(
    changed_paths: &[PathBuf],
    watch_paths: &[String],
    dependency_map: &HashMap<String, HashSet<PathBuf>>,
) -> Vec<String> {
    if changed_paths
        .iter()
        .any(|path| is_global_rerun_trigger(path))
    {
        return watch_paths.to_vec();
    }

    let mut impacted = Vec::new();
    for file_path in watch_paths {
        let dependencies = dependency_map.get(file_path);
        let matches = changed_paths.iter().any(|changed| {
            same_file(file_path, changed)
                || dependencies
                    .is_some_and(|deps| deps.iter().any(|dependency| dependency == changed))
        });
        if matches {
            impacted.push(file_path.clone());
        }
    }

    impacted
}

/// Whether an event can mean a file's content changed. On Linux the
/// watcher also reports a file being opened or closed after reading
/// (inotify `IN_OPEN` / `IN_CLOSE_NOWRITE`); tarn reads the files itself
/// on every run, so those would set off a run after each run. Closing a
/// file that was open for writing is a change.
fn changes_content(kind: &EventKind) -> bool {
    match kind {
        EventKind::Access(access) => matches!(access, AccessKind::Close(AccessMode::Write)),
        _ => true,
    }
}

fn is_global_rerun_trigger(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    name.starts_with("tarn.env") || name == "tarn.config.yaml"
}

fn is_test_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(crate::runner::is_test_file_name)
}

/// `file` (as discovery spells it) is the changed path `changed`
/// (canonical when it still exists).
fn same_file(file: &str, changed: &Path) -> bool {
    canonical_or_original(Path::new(file)).is_some_and(|path| path == changed)
}

fn canonical_or_original(path: &Path) -> Option<PathBuf> {
    if path.as_os_str().is_empty() {
        None
    } else {
        Some(std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()))
    }
}

fn clear_screen() {
    eprint!("\x1B[2J\x1B[1;1H");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use tempfile::TempDir;

    fn write(dir: &TempDir, name: &str, content: &str) -> PathBuf {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        std::fs::canonicalize(path).unwrap()
    }

    fn step_file(request: &str) -> String {
        format!(
            "name: t\nsteps:\n  - name: s\n    request:\n      method: POST\n      url: http://x\n{request}"
        )
    }

    fn display(path: &Path) -> String {
        path.display().to_string()
    }

    #[test]
    fn env_and_config_files_rerun_everything() {
        let files = vec!["a.tarn.yaml".to_string(), "b.tarn.yaml".to_string()];
        for trigger in ["tarn.env.yaml", "tarn.env.local.yaml", "tarn.config.yaml"] {
            assert_eq!(
                rerun_targets(&[PathBuf::from(trigger)], &files, &HashMap::new()),
                files,
                "{trigger}"
            );
        }
        assert!(rerun_targets(&[PathBuf::from("README.md")], &files, &HashMap::new()).is_empty());
    }

    #[test]
    fn reruns_only_impacted_roots_for_include_changes() {
        let watch_paths = vec![
            "tests/a.tarn.yaml".to_string(),
            "tests/b.tarn.yaml".to_string(),
        ];
        let dependency_map = HashMap::from([
            (
                "tests/a.tarn.yaml".to_string(),
                HashSet::from([PathBuf::from("/tmp/shared-auth.tarn.yaml")]),
            ),
            ("tests/b.tarn.yaml".to_string(), HashSet::new()),
        ]);

        let impacted = rerun_targets(
            &[PathBuf::from("/tmp/shared-auth.tarn.yaml")],
            &watch_paths,
            &dependency_map,
        );
        assert_eq!(impacted, vec!["tests/a.tarn.yaml".to_string()]);
    }

    #[test]
    fn a_file_depends_on_its_body_file_multipart_files_and_includes() {
        let dir = TempDir::new().unwrap();
        let body = write(&dir, "tests/payloads/user.json", "{}");
        let upload = write(&dir, "fixtures/avatar.png", "png");
        let include = write(
            &dir,
            "tests/shared/login.tarn.yaml",
            "- name: login\n  request: { method: GET, url: http://x }\n",
        );
        let file = write(
            &dir,
            "tests/users.tarn.yaml",
            "name: t\nsetup:\n  - include: ./shared/login.tarn.yaml\ntests:\n  create:\n    steps:\n      - name: s\n        request:\n          method: POST\n          url: http://x\n          body_file: payloads/user.json\n      - name: upload\n        request:\n          method: POST\n          url: http://x\n          multipart:\n            files:\n              - name: avatar\n                path: ../fixtures/avatar.png\n      - name: templated\n        request:\n          method: POST\n          url: http://x\n          body_file: \"payloads/{{ env.kind }}.json\"\n",
        );

        let dependencies = file_dependencies(&file);
        assert_eq!(dependencies, HashSet::from([body, upload, include]));
    }

    #[test]
    fn a_broken_file_has_no_dependencies() {
        let dir = TempDir::new().unwrap();
        let file = write(&dir, "broken.tarn.yaml", "name: [unclosed\n");
        assert!(file_dependencies(&file).is_empty());
    }

    #[test]
    fn a_body_file_change_reruns_the_file_that_reads_it() {
        let dir = TempDir::new().unwrap();
        let body = write(&dir, "user.json", "{}");
        let reader = write(
            &dir,
            "reader.tarn.yaml",
            &step_file("      body_file: user.json\n"),
        );
        let other = write(&dir, "other.tarn.yaml", &step_file(""));
        let mut state = WatchState::new(vec![display(&reader), display(&other)]);
        let discover_calls = Cell::new(0);
        let discover = || {
            discover_calls.set(discover_calls.get() + 1);
            Ok(vec![])
        };

        assert_eq!(state.apply(&[body], &discover), [display(&reader)]);
        assert_eq!(
            state.apply(std::slice::from_ref(&other), &discover),
            [display(&other)]
        );
        assert_eq!(discover_calls.get(), 0, "known files need no discovery");
    }

    #[test]
    fn a_new_test_file_is_discovered_and_run() {
        let dir = TempDir::new().unwrap();
        let old = write(&dir, "old.tarn.yaml", &step_file(""));
        let mut state = WatchState::new(vec![display(&old)]);
        let new = write(
            &dir,
            "new.tarn.yaml",
            &step_file("      body_file: new.json\n"),
        );
        let body = write(&dir, "new.json", "{}");
        let listed = vec![display(&new), display(&old)];

        assert_eq!(
            state.apply(std::slice::from_ref(&new), &|| Ok(listed.clone())),
            [display(&new)]
        );
        assert_eq!(state.files, listed);
        // Its dependencies are watched from now on.
        assert_eq!(
            state.apply(&[body], &|| Ok(listed.clone())),
            [display(&new)]
        );
    }

    #[test]
    fn a_deleted_test_file_is_dropped() {
        let dir = TempDir::new().unwrap();
        let kept = write(&dir, "kept.tarn.yaml", &step_file(""));
        let gone = write(&dir, "gone.tarn.yaml", &step_file(""));
        let mut state = WatchState::new(vec![display(&kept), display(&gone)]);
        std::fs::remove_file(&gone).unwrap();

        let targets = state.apply(&[gone], &|| Ok(vec![display(&kept)]));
        assert!(targets.is_empty(), "{targets:?}");
        assert_eq!(state.files, [display(&kept)]);
    }

    #[test]
    fn a_failed_listing_keeps_the_files_watched() {
        let dir = TempDir::new().unwrap();
        let old = write(&dir, "old.tarn.yaml", &step_file(""));
        let mut state = WatchState::new(vec![display(&old)]);
        let new = write(&dir, "new.tarn.yaml", &step_file(""));
        let targets = state.apply(&[new], &|| Err("tests/: permission denied".into()));
        assert!(targets.is_empty());
        assert_eq!(state.files, [display(&old)]);
    }

    #[test]
    fn reading_a_file_is_not_a_change() {
        use notify::event::{CreateKind, DataChange, ModifyKind, RemoveKind};
        for read in [
            EventKind::Access(AccessKind::Open(AccessMode::Any)),
            EventKind::Access(AccessKind::Close(AccessMode::Read)),
            EventKind::Access(AccessKind::Read),
            EventKind::Access(AccessKind::Any),
        ] {
            assert!(!changes_content(&read), "{read:?}");
        }
        for change in [
            EventKind::Access(AccessKind::Close(AccessMode::Write)),
            EventKind::Create(CreateKind::File),
            EventKind::Modify(ModifyKind::Data(DataChange::Content)),
            EventKind::Remove(RemoveKind::File),
            EventKind::Any,
        ] {
            assert!(changes_content(&change), "{change:?}");
        }
    }

    #[test]
    fn unrelated_changes_run_nothing() {
        let dir = TempDir::new().unwrap();
        let file = write(&dir, "a.tarn.yaml", &step_file(""));
        let mut state = WatchState::new(vec![display(&file)]);
        let notes = write(&dir, "notes.md", "x");
        assert!(state
            .apply(&[notes], &|| panic!("no discovery expected"))
            .is_empty());
    }

    #[test]
    fn a_file_depends_on_its_bench_data_and_the_files_of_deferred_steps() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["own.csv", "shared.json", "undo.json"] {
            std::fs::write(dir.path().join(name), "[]").unwrap();
        }
        let file = dir.path().join("a.tarn.yaml");
        std::fs::write(
            &file,
            "name: a\ndefaults: { bench: { data: { file: shared.json } } }\nsteps:\n  - name: s\n    request: { method: GET, url: 'http://x' }\n    bench: { data: { file: own.csv } }\n    defer:\n      - name: undo\n        request: { method: POST, url: 'http://x', body_file: undo.json }\n",
        )
        .unwrap();
        let dependencies = file_dependencies(&file);
        for name in ["own.csv", "shared.json", "undo.json"] {
            assert!(
                dependencies.iter().any(|path| path.ends_with(name)),
                "{name}: {dependencies:?}"
            );
        }
    }
}
