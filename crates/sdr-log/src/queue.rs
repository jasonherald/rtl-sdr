//! The lines on their way from the threads that log to the writer.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};

/// The most lines that wait for the disk: minutes of a scan with the switch
/// on. With lines of the full length they take 32 MiB of memory.
pub(crate) const QUEUE_LINES: usize = 4096;

/// A line, and how many were dropped just before it.
pub(crate) struct Entry {
    pub(crate) line: String,
    pub(crate) lost: u64,
}

pub(crate) enum Message {
    Line(Entry),
    /// Only wakes the writer.
    Wake,
    /// Answered once the lines before it are in the file.
    Flush(SyncSender<()>),
}

impl Message {
    /// The line in it. Call it when those before it are in the file: for a
    /// flush this is the answer.
    pub(crate) fn into_line(self) -> Option<Entry> {
        match self {
            Self::Line(entry) => return Some(entry),
            Self::Wake => {}
            Self::Flush(done) => {
                let _ = done.try_send(());
            }
        }
        None
    }
}

pub(crate) struct Queue {
    to_writer: SyncSender<Message>,
    /// Dropped since the last line that went in.
    lost: Arc<AtomicU64>,
}

/// The end of the queue that the writer has.
pub(crate) struct Lines {
    pub(crate) entries: Receiver<Message>,
    pub(crate) waker: SyncSender<Message>,
    pub(crate) lost: Arc<AtomicU64>,
}

impl Queue {
    pub(crate) fn new() -> (Self, Lines) {
        let (to_writer, entries) = sync_channel(QUEUE_LINES);
        let lost = Arc::new(AtomicU64::new(0));
        let lines = Lines {
            entries,
            waker: to_writer.clone(),
            lost: Arc::clone(&lost),
        };
        (Self { to_writer, lost }, lines)
    }

    /// Never waits for the writer.
    pub(crate) fn offer(&self, line: String) {
        let lost = self.lost.swap(0, Ordering::Relaxed);
        let entry = Message::Line(Entry { line, lost });
        if let Err(TrySendError::Full(_)) = self.to_writer.try_send(entry) {
            self.lost.fetch_add(lost + 1, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_queue_drops_the_line_and_the_next_one_says_how_many() {
        let (queue, lines) = Queue::new();
        let next = || {
            lines
                .entries
                .recv()
                .ok()
                .and_then(Message::into_line)
                .expect("a line")
        };
        for n in 0..QUEUE_LINES + 3 {
            queue.offer(n.to_string());
        }
        let first = next();
        assert_eq!((&*first.line, first.lost), ("0", 0));
        queue.offer("after".to_owned());
        queue.offer("dropped".to_owned());
        let rest: Vec<_> = lines
            .entries
            .try_iter()
            .filter_map(Message::into_line)
            .collect();
        assert_eq!(rest.len(), QUEUE_LINES);
        let (last, before) = rest.split_last().expect("lines");
        assert_eq!((&*last.line, last.lost), ("after", 3));
        assert!(before.iter().all(|entry| entry.lost == 0));
        queue.offer("later".to_owned());
        assert_eq!(next().lost, 1);
        assert_eq!(lines.lost.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_line_after_the_end_of_the_writer_is_no_fault() {
        let (queue, lines) = Queue::new();
        drop(lines);
        queue.offer("late".to_owned());
    }
}
