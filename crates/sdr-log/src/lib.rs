//! The app's log. It goes to two places, and neither changes the other:
//!
//! - The standard output, with the filter in `RUST_LOG`, as
//!   `tracing_subscriber::fmt::init` sets it up.
//! - A log file, always at `info`, whatever `RUST_LOG` says. A switch adds
//!   the `debug` lines of the diagnostic targets ([`sdr_types::diag`]).
//!
//! The thread that logs formats its line and puts it in a queue. Only the
//! writer's own thread touches the disk, so the receiver never waits for it.
//! If the queue is full, the line is dropped, and the next line that gets
//! through is preceded by one that says how many were.
//!
//! Each line goes to the kernel on its own and at once. A crash or a kill of
//! the app loses what is still in the queue, which is a few lines at most
//! unless the disk is slow. If the whole machine goes down, the last
//! [`SYNC_INTERVAL`] can be missing too.

use std::io;
use std::panic::{self, PanicHookInfo};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use tracing_subscriber::EnvFilter;
use tracing_subscriber::util::SubscriberInitExt;

mod line;
mod queue;
mod roll;
mod status;
mod tee;
mod writer;

use queue::Queue;
use status::Status;
use tee::{FileFilter, Tee};
use writer::{Flusher, Writer};

pub use roll::{FILE_BYTES, FILES};
pub use status::Trouble;
pub use writer::SYNC_INTERVAL;

/// How long the end of the app waits for the last lines. A disk that hangs
/// must not keep the app from ending.
const QUIT_PATIENCE: Duration = Duration::from_secs(2);

/// How long a panic waits for the file, before its line and after it.
const PANIC_PATIENCE: Duration = Duration::from_millis(250);

/// Why there is no log file, for now or at all.
#[derive(Debug, thiserror::Error)]
pub enum LogError {
    #[error("another process writes the log file")]
    Busy,
    #[error("something else is in the place of {}", path.display())]
    InTheWay { path: PathBuf },
    #[error("cannot {action} {}: {source}", path.display())]
    Io {
        action: &'static str,
        path: PathBuf,
        source: io::Error,
    },
}

/// The subscriber could not be installed: the process has one already.
#[derive(Debug, thiserror::Error)]
#[error("cannot install the log: {0}")]
pub struct InstallError(String);

/// The switch and the place of the log file, for the UI.
#[derive(Clone, Debug)]
pub struct LogControl {
    debug: Arc<AtomicBool>,
    dir: Arc<Path>,
    status: Status,
}

impl LogControl {
    /// For a log in `dir`. With `debug` the switch is on from the start.
    #[must_use]
    pub fn new(dir: &Path, debug: bool) -> Self {
        Self {
            debug: Arc::new(AtomicBool::new(debug)),
            dir: Arc::from(dir),
            status: Status::default(),
        }
    }

    /// Whether the file gets the `debug` lines of the diagnostic targets.
    #[must_use]
    pub fn is_debug(&self) -> bool {
        self.debug.load(Ordering::Relaxed)
    }

    /// Takes effect with the next line, on every thread.
    pub fn set_debug(&self, on: bool) {
        self.debug.store(on, Ordering::Relaxed);
        // `tracing` keeps for each line whether anybody wants it.
        tracing::callsite::rebuild_interest_cache();
    }

    /// Why no log is written at the moment. `None` if all is well.
    #[must_use]
    pub fn trouble(&self) -> Option<Trouble> {
        self.status.get()
    }

    /// The directory of the log files.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

/// Writes the last lines when it is dropped. Keep it until the app ends.
#[must_use = "the log file ends when this is dropped"]
pub struct LogGuard {
    /// `None` if the system gave no thread.
    writer: Option<writer::Handle>,
}

impl LogGuard {
    /// From now on a panic is in the log too, before the hook that is there
    /// now has its turn. It is in the file when the hook is done, because a
    /// panic in a callback from C ends the app there.
    pub fn log_panics(&self) {
        let Some(flusher) = self.writer.as_ref().map(writer::Handle::flusher) else {
            return;
        };
        let before = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            log_panic(&flusher, info);
            before(info);
        }));
    }
}

/// Waits twice for [`PANIC_PATIENCE`] at most.
fn log_panic(flusher: &Flusher, info: &PanicHookInfo<'_>) {
    flusher.write_through(PANIC_PATIENCE, || {
        tracing::error!(
            thread = thread::current().name(),
            location = info.location().map(tracing::field::display),
            "panic: {}",
            info.payload_as_str().unwrap_or("(no text)"),
        );
    });
}

impl Drop for LogGuard {
    fn drop(&mut self) {
        if let Some(writer) = &self.writer {
            writer.finish(QUIT_PATIENCE);
        }
    }
}

/// Set up the log of this process. The log file is opened later, by its own
/// thread. If that fails there is a warning, and the writer tries again until
/// it succeeds or the app ends.
///
/// # Errors
///
/// Returns [`InstallError`] if the process has a subscriber already.
pub fn install(control: &LogControl) -> Result<LogGuard, InstallError> {
    let console = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .finish();
    let (queue, lines) = Queue::new();
    let filter = FileFilter::new(Arc::clone(&control.debug));
    Tee::new(console, filter, queue)
        .try_init()
        .map_err(|error| InstallError(error.to_string()))?;
    let writer = Writer::new(control.dir(), lines, control.status.clone(), Box::new(warn));
    let writer = writer
        .spawn()
        .inspect_err(|error| tracing::warn!(%error, "there is no log file: no thread for it"))
        .inspect_err(|_| control.status.set(Some(Trouble::Ended)))
        .ok();
    Ok(LogGuard { writer })
}

/// One warning for each trouble. It goes to the standard output, and to the file once
/// there is one.
fn warn(error: &LogError) {
    tracing::warn!(%error, "the log file cannot be written, trying again");
}
