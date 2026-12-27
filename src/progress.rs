//! A line on stderr that shows how far the scan is, while stderr is a terminal.

use std::io::{self, IsTerminal, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{Builder, JoinHandle};
use std::time::Duration;

use crate::text;

const FIRST: Duration = Duration::from_millis(500);
const EVERY: Duration = Duration::from_millis(100);
const ERASE: &str = "\r\x1b[K";

/// Erases its line when it is dropped.
pub(crate) struct Progress {
    files: Arc<AtomicU64>,
    line: Option<(Sender<()>, JoinHandle<()>)>,
}

impl Progress {
    pub(crate) fn start(is_wanted: bool) -> Self {
        let files = Arc::new(AtomicU64::new(0));
        let is_dumb = std::env::var_os("TERM").is_none_or(|term| term == "dumb");
        let is_shown = is_wanted && !is_dumb && io::stderr().is_terminal();
        let line = is_shown.then(|| {
            let files = Arc::clone(&files);
            let (sender, receiver) = mpsc::channel();
            let draw = move || {
                let mut pause = FIRST;
                while receiver.recv_timeout(pause) == Err(RecvTimeoutError::Timeout) {
                    let found = text::count(files.load(Ordering::Relaxed), "file", "files");
                    // Without a working stderr there is nobody to tell.
                    let _ = write!(io::stderr(), "{ERASE}{found} found");
                    pause = EVERY;
                }
                let _ = write!(io::stderr(), "{ERASE}");
            };
            // The line is a convenience, and the scan goes on without it.
            Some((sender, Builder::new().spawn(draw).ok()?))
        });
        Self {
            files,
            line: line.flatten(),
        }
    }

    pub(crate) fn add(&self, files: u64) {
        self.files.fetch_add(files, Ordering::Relaxed);
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        if let Some((sender, line)) = self.line.take() {
            drop(sender);
            // The thread cannot fail in a way that matters after the scan.
            let _ = line.join();
        }
    }
}
