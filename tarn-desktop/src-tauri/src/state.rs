use crate::error::AppResult;
use crate::sidecar::{binary, RunHandle};
use dashmap::DashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

/// Process-wide state: the live runs, by `run_id` (each removes itself
/// when its `tarn` process has exited), and the `tarn` binary chosen in
/// Settings, if any.
#[derive(Clone, Default)]
pub struct AppState {
    pub runs: Arc<DashMap<String, RunHandle>>,
    pub chosen_binary: Arc<RwLock<Option<PathBuf>>>,
}

impl AppState {
    pub fn new() -> Self {
        Self::default()
    }

    /// The `tarn` binary to run: the one chosen in Settings, else the
    /// first [`binary::resolve_tarn`] finds.
    pub fn tarn(&self) -> AppResult<PathBuf> {
        let chosen = self
            .chosen_binary
            .read()
            .expect("binary setting lock poisoned")
            .clone();
        binary::resolve_tarn(chosen.as_deref())
    }
}
