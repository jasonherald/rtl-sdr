//! The thread that writes the log file. Nothing else touches the disk.
//!
//! While there is no file the lines stay in the queue, so a second instance
//! of the app, or a start before the last run has quite ended, loses none of
//! its first ones.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use crate::LogError;
use crate::line;
use crate::queue::{Entry, Lines, Message, QUEUE_LINES};
use crate::roll::{Limits, RollingFile};
use crate::status::{Status, Trouble};

const THREAD_NAME: &str = "log-file";

/// The longest time that a line is in the memory of the system alone.
pub const SYNC_INTERVAL: Duration = Duration::from_secs(5);

/// The time between two tries to open the file.
const RETRY_INTERVAL: Duration = Duration::from_secs(1);

/// How long another process may hold the file before that is worth a
/// warning. The last run of the app can still be ending, and a second start
/// that only raises the window of the first is over sooner.
const BUSY_PATIENCE: Duration = Duration::from_secs(5);

/// Between two tries to put a flush into a full queue.
const FULL_QUEUE_PAUSE: Duration = Duration::from_millis(1);

/// Told of each trouble once. It is a new one if the log was well in between.
pub(crate) type Warn = Box<dyn FnMut(&LogError) + Send>;

pub(crate) struct Writer {
    dir: PathBuf,
    limits: Limits,
    lines: Lines,
    stop: Arc<AtomicBool>,
    started: Instant,
    status: Status,
    warn: Warn,
    /// Since the log was last well.
    warned: bool,
    file: Option<RollingFile>,
    /// A line that was not written yet.
    pending: Option<Entry>,
    /// Since when there are lines that the disk may not have.
    unsynced: Option<Instant>,
}

/// Waits until what is logged is in the file.
#[derive(Clone)]
pub(crate) struct Flusher {
    waker: SyncSender<Message>,
    thread: Thread,
}

impl Flusher {
    /// Returns whether all lines from before are in the file. Waits no longer
    /// than `patience`, and not at all on the thread that would write them.
    pub(crate) fn flush(&self, patience: Duration) -> bool {
        if thread::current().id() == self.thread.id() {
            return false;
        }
        let end = Instant::now() + patience;
        // Without a file it sleeps until its next try.
        self.thread.unpark();
        let (done, is_done) = mpsc::sync_channel(1);
        let mut message = Message::Flush(done);
        while let Err(error) = self.waker.try_send(message) {
            match error {
                TrySendError::Full(back) if Instant::now() < end => message = back,
                _ => return false,
            }
            thread::sleep(FULL_QUEUE_PAUSE);
        }
        let left = end.saturating_duration_since(Instant::now());
        is_done.recv_timeout(left).is_ok()
    }

    /// Run `log`, and wait until what it logs is in the file. Waits twice for
    /// `patience` at most.
    pub(crate) fn write_through(&self, patience: Duration, log: impl FnOnce()) {
        // A full queue would drop the line.
        self.flush(patience);
        log();
        self.flush(patience);
    }
}

/// Dropped when the thread ends, also by a panic.
struct EndOfThread {
    status: Status,
    _ends: mpsc::Sender<()>,
}

impl Drop for EndOfThread {
    fn drop(&mut self) {
        if thread::panicking() {
            self.status.set(Some(Trouble::Ended));
        }
    }
}

/// The end of the thread for the one that started it.
pub(crate) struct Handle {
    stop: Arc<AtomicBool>,
    flusher: Flusher,
    /// Gets nothing. Its other end goes with the thread.
    done: Receiver<()>,
}

impl Handle {
    pub(crate) fn flusher(&self) -> Flusher {
        self.flusher.clone()
    }

    /// Write what is in the queue, but wait no longer than `patience`.
    pub(crate) fn finish(&self, patience: Duration) {
        self.stop.store(true, Ordering::Release);
        // A full queue means that the thread is awake.
        let _ = self.flusher.waker.try_send(Message::Wake);
        self.flusher.thread.unpark();
        let _ = self.done.recv_timeout(patience);
    }
}

impl Writer {
    pub(crate) fn new(dir: &Path, lines: Lines, status: Status, warn: Warn) -> Self {
        Self {
            dir: dir.to_owned(),
            limits: Limits::APP,
            lines,
            stop: Arc::new(AtomicBool::new(false)),
            started: Instant::now(),
            status,
            warn,
            warned: false,
            file: None,
            pending: None,
            unsynced: None,
        }
    }

    pub(crate) fn spawn(mut self) -> io::Result<Handle> {
        let stop = Arc::clone(&self.stop);
        let waker = self.lines.waker.clone();
        let (ends, done) = mpsc::channel();
        let thread = thread::Builder::new()
            .name(THREAD_NAME.to_owned())
            .spawn(move || {
                let _end = EndOfThread {
                    status: self.status.clone(),
                    _ends: ends,
                };
                self.run();
            })?;
        Ok(Handle {
            stop,
            flusher: Flusher {
                waker,
                thread: thread.thread().clone(),
            },
            done,
        })
    }

    fn run(&mut self) {
        while !self.stop.load(Ordering::Acquire) {
            if self.is_open() {
                self.pending = self.next();
                self.write_pending();
                self.sync_if_due();
            } else {
                thread::park_timeout(RETRY_INTERVAL);
            }
        }
        self.drain();
    }

    /// The last lines. Other threads can still add some, so there is an end.
    fn drain(&mut self) {
        for _ in 0..=QUEUE_LINES {
            if !self.is_open() {
                return;
            }
            self.pending = self.lines.entries.try_iter().find_map(Message::into_line);
            if self.pending.is_none() {
                break;
            }
            self.write_pending();
        }
        let lost = self.lines.lost.swap(0, Ordering::Relaxed);
        if let Some(file) = &mut self.file {
            let _ = tell_loss(file, lost).and_then(|()| file.sync());
        }
    }

    /// Whether there is a file and nothing waits for it, after a try to get
    /// there.
    fn is_open(&mut self) -> bool {
        if self.file.is_none() {
            match RollingFile::open(&self.dir, self.limits) {
                Ok(file) if file.is_in_place() => self.file = Some(file),
                Ok(_) => self.trouble(&LogError::InTheWay {
                    path: self.dir.clone(),
                }),
                Err(error) => self.trouble(&error),
            }
            self.write_pending();
            if self.file.is_some() {
                self.status.set(None);
            }
        }
        self.file.is_some()
    }

    /// The next line, or `None` if it is time for something else.
    fn next(&self) -> Option<Entry> {
        let entries = &self.lines.entries;
        let Some(since) = self.unsynced else {
            return entries.recv().ok().and_then(Message::into_line);
        };
        let left = SYNC_INTERVAL.saturating_sub(since.elapsed());
        entries.recv_timeout(left).ok().and_then(Message::into_line)
    }

    fn write_pending(&mut self) {
        let (Some(file), Some(entry)) = (&mut self.file, &mut self.pending) else {
            return;
        };
        // Asked once in an interval, so that no line goes to a deleted file.
        if self.unsynced.is_none() && !file.is_in_place() {
            self.file = None;
            return;
        }
        let written = tell_loss(file, entry.lost).and_then(|()| {
            entry.lost = 0;
            file.append(&entry.line)
        });
        match written {
            Ok(()) => {
                self.pending = None;
                self.unsynced.get_or_insert_with(Instant::now);
            }
            Err(error) => self.trouble(&error),
        }
    }

    fn sync_if_due(&mut self) {
        let due = |since: Instant| since.elapsed() >= SYNC_INTERVAL;
        if !self.unsynced.is_some_and(due) {
            return;
        }
        self.unsynced = None;
        let Some(file) = &self.file else {
            return;
        };
        if !file.is_in_place() {
            self.file = None;
            return;
        }
        match file.sync() {
            // Not sooner: a disk that is nearly full takes a line at times.
            Ok(()) => self.warned = false,
            Err(error) => self.trouble(&error),
        }
    }

    /// There is no file to write to.
    fn trouble(&mut self, error: &LogError) {
        self.file = None;
        self.unsynced = None;
        let can_pass = matches!(error, LogError::Busy);
        if can_pass && self.started.elapsed() < BUSY_PATIENCE {
            return;
        }
        self.status.set(Some(error.into()));
        if !std::mem::replace(&mut self.warned, true) {
            (self.warn)(error);
        }
    }
}

fn tell_loss(file: &mut RollingFile, lost: u64) -> Result<(), LogError> {
    if lost == 0 {
        return Ok(());
    }
    file.append(&line::of_loss(lost))
}

#[cfg(test)]
mod tests;
