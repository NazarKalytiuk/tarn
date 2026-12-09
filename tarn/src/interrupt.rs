//! Stopping a run early without skipping its clean-up.
//!
//! An [`Interrupt`] travels in [`crate::runner::RunOptions`]. Once it is
//! requested — the CLI does on the first SIGINT / SIGTERM (Ctrl-C) — the
//! runner lets the step in flight finish, then reports every setup and
//! test step it has not started as
//! [`crate::assert::types::FailureCategory::SkippedDueToInterrupt`]:
//! tests already started still run their `teardown:`, a test not yet
//! started is reported with its steps skipped (it set nothing up, so its
//! teardown does not run), and a file's `teardown:` runs unless the
//! interrupt came before the file started.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Exit code of an interrupted run: 128 + SIGINT, the shell convention.
pub const INTERRUPTED_EXIT_CODE: i32 = 130;

/// A request to stop a run, shared by every clone. Not requested until
/// [`Interrupt::request`] is called.
#[derive(Debug, Clone, Default)]
pub struct Interrupt(Arc<AtomicBool>);

impl Interrupt {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask the run to stop, as described in the module docs.
    pub fn request(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_requested(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_reaches_every_clone() {
        let interrupt = Interrupt::new();
        let clone = interrupt.clone();
        assert!(!clone.is_requested());
        interrupt.request();
        assert!(clone.is_requested());
        assert!(
            !Interrupt::new().is_requested(),
            "a new one is not requested"
        );
    }
}
