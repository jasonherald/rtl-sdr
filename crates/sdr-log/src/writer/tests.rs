use super::*;
use crate::queue::Queue;
use std::fs::{self, OpenOptions};
use std::sync::Mutex;
use tempfile::TempDir;

/// For what another thread does.
const DEADLINE: Duration = Duration::from_secs(30);

const NONE: [&str; 0] = [];

type Warnings = Arc<Mutex<Vec<String>>>;

struct Rig {
    temp: TempDir,
    queue: Queue,
    writer: Writer,
    warnings: Warnings,
}

/// A writer for the directory `logs`, which is not there yet.
fn rig() -> Rig {
    let temp = tempfile::tempdir().expect("a directory");
    let (queue, lines) = Queue::new();
    let warnings = Warnings::default();
    let told = Arc::clone(&warnings);
    let warn = move |error: &LogError| told.lock().expect("no panic").push(error.to_string());
    let writer = Writer::new(
        &temp.path().join("logs"),
        lines,
        Status::default(),
        Box::new(warn),
    );
    Rig {
        temp,
        queue,
        writer,
        warnings,
    }
}

impl Rig {
    fn offer(&self, lines: &[&str]) {
        for line in lines {
            self.queue.offer(format!("{line}\n"));
        }
    }

    fn logs(&self) -> PathBuf {
        self.temp.path().join("logs")
    }

    fn text(&self) -> String {
        fs::read_to_string(self.logs().join("sdr-rs.log")).unwrap_or_default()
    }

    fn warnings(&self) -> Vec<String> {
        self.warnings.lock().expect("no panic").clone()
    }

    /// One pass of the thread with a line in the queue.
    fn write_one(&mut self) {
        if self.writer.is_open() {
            self.writer.pending = self.writer.next();
            self.writer.write_pending();
        }
    }
}

fn wait_for(what: &str, mut is_so: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is_so() {
        assert!(start.elapsed() < DEADLINE, "{what}");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_line_is_in_the_file_soon_and_without_a_stop() {
    let Rig {
        temp,
        queue,
        writer,
        ..
    } = rig();
    let file = temp.path().join("logs/sdr-rs.log");
    let handle = writer.spawn().expect("a thread");
    for (line, all) in [("a\n", "a\n"), ("b\n", "a\nb\n")] {
        queue.offer(line.to_owned());
        wait_for(line, || {
            fs::read_to_string(&file).is_ok_and(|text| text == all)
        });
    }
    handle.finish(DEADLINE);
}

#[test]
fn the_end_writes_what_is_in_the_queue_and_what_was_lost_after_it() {
    let rig = rig();
    for _ in 0..QUEUE_LINES + 2 {
        rig.queue.offer("x\n".to_owned());
    }
    let file = rig.logs().join("sdr-rs.log");
    rig.writer.stop.store(true, Ordering::Release);
    rig.writer.spawn().expect("a thread").finish(DEADLINE);
    let text = fs::read_to_string(file).expect("a log file");
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), QUEUE_LINES + 1);
    assert!(lines[QUEUE_LINES].ends_with("lost=2"), "{text}");
}

#[test]
fn an_idle_writer_ends_at_once() {
    let rig = rig();
    let file = rig.logs().join("sdr-rs.log");
    let handle = rig.writer.spawn().expect("a thread");
    wait_for("the file", || file.exists());
    let start = Instant::now();
    handle.finish(DEADLINE);
    assert!(start.elapsed() < DEADLINE / 2);
}

#[test]
fn a_writer_that_does_not_end_is_not_waited_for() {
    let rig = rig();
    let (_ends, done) = mpsc::channel();
    let handle = Handle {
        stop: Arc::clone(&rig.writer.stop),
        flusher: Flusher {
            waker: rig.writer.lines.waker.clone(),
            thread: thread::current(),
        },
        done,
    };
    handle.finish(Duration::from_millis(1));
}

#[test]
fn the_line_of_a_loss_stands_where_the_lines_are_missing() {
    let mut rig = rig();
    for _ in 0..QUEUE_LINES + 5 {
        rig.queue.offer("x\n".to_owned());
    }
    rig.write_one();
    rig.offer(&["after"]);
    for _ in 0..QUEUE_LINES {
        rig.write_one();
    }
    let text = rig.text();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), QUEUE_LINES + 2);
    assert!(lines[QUEUE_LINES].ends_with("lost=5"));
    assert_eq!(lines[QUEUE_LINES + 1], "after");
}

#[test]
fn a_full_disk_has_one_warning_and_loses_no_line_of_the_queue() {
    let mut rig = rig();
    rig.offer(&["a", "b", "c", "d"]);
    for written in ["a\n", "a\nb\nc\n"] {
        rig.write_one();
        assert_eq!(rig.text(), written);
        let full = OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .expect("the full device");
        rig.writer.file.as_mut().expect("a file").replace_file(full);
        rig.write_one();
        assert!(rig.writer.file.is_none());
        assert_eq!(rig.writer.status.get(), Some(Trouble::DiskFull));
        assert_eq!(rig.text(), written);
        // There is room again.
        assert!(rig.writer.is_open());
        assert_eq!(rig.writer.status.get(), None);
    }
    assert_eq!(rig.text(), "a\nb\nc\nd\n");
    let warnings = rig.warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].starts_with("cannot write "), "{warnings:?}");
    assert!(warnings[0].contains("No space left"), "{warnings:?}");
}

#[test]
fn a_directory_that_cannot_be_made_has_one_warning_and_can_come_later() {
    let mut rig = rig();
    fs::write(rig.logs(), "in the way").expect("change the files");
    rig.offer(&["a", "b"]);
    for _ in 0..3 {
        rig.write_one();
    }
    assert_eq!(rig.warnings().len(), 1);
    fs::remove_file(rig.logs()).expect("change the files");
    rig.write_one();
    rig.write_one();
    assert_eq!(rig.text(), "a\nb\n");
}

#[test]
fn another_process_is_waited_for_before_it_is_worth_a_warning() {
    let mut rig = rig();
    let other = RollingFile::open(&rig.logs(), Limits::APP).expect("open the log");
    rig.offer(&["a"]);
    rig.write_one();
    assert_eq!(rig.warnings(), NONE);
    rig.writer.started = Instant::now().checked_sub(BUSY_PATIENCE).expect("a past");
    rig.write_one();
    rig.write_one();
    assert_eq!(rig.warnings(), ["another process writes the log file"]);
    assert_eq!(rig.writer.status.get(), Some(Trouble::OtherCopy));
    assert_eq!(rig.text(), "");
    drop(other);
    rig.write_one();
    assert_eq!(rig.text(), "a\n");
}

#[test]
fn a_second_instance_that_only_raises_the_window_says_and_writes_nothing() {
    let rig = rig();
    let _other = RollingFile::open(&rig.logs(), Limits::APP).expect("open the log");
    rig.offer(&["a"]);
    let (warnings, file) = (Arc::clone(&rig.warnings), rig.logs().join("sdr-rs.log"));
    rig.writer.spawn().expect("a thread").finish(DEADLINE);
    assert!(warnings.lock().expect("no panic").is_empty());
    assert_eq!(fs::read_to_string(file).expect("a log file"), "");
}

#[test]
fn a_log_that_the_user_deletes_starts_again_with_the_next_line() {
    let mut rig = rig();
    rig.offer(&["a", "b"]);
    rig.write_one();
    rig.writer.unsynced = None;
    fs::remove_dir_all(rig.logs()).expect("change the files");
    rig.write_one();
    assert!(rig.writer.is_open());
    assert_eq!(rig.text(), "b\n");
    assert_eq!(rig.warnings(), NONE);
}

#[test]
fn the_disk_has_each_line_after_the_interval() {
    let mut rig = rig();
    rig.offer(&["a"]);
    rig.write_one();
    rig.writer.sync_if_due();
    assert!(rig.writer.unsynced.is_some());
    rig.writer.unsynced = Instant::now().checked_sub(SYNC_INTERVAL);
    // No line comes, and the writer goes on all the same.
    assert!(rig.writer.next().is_none());
    let synced = |rig: &Rig| rig.writer.file.as_ref().map(|file| file.synced.get());
    assert_eq!(synced(&rig), Some(0));
    rig.writer.sync_if_due();
    assert_eq!(synced(&rig), Some(2));
    assert!(rig.writer.unsynced.is_none());
}

#[test]
fn a_trouble_that_comes_back_after_the_log_was_well_is_told_again() {
    let mut rig = rig();
    for round in 1..=2 {
        fs::write(rig.logs(), "in the way").expect("change the files");
        rig.offer(&["a"]);
        rig.writer.unsynced = None;
        for _ in 0..3 {
            rig.write_one();
        }
        assert_eq!(rig.warnings().len(), round);
        assert_eq!(rig.writer.status.get(), Some(Trouble::InTheWay));
        fs::remove_file(rig.logs()).expect("change the files");
        rig.writer.drain();
        assert_eq!(rig.text(), "a\n");
        assert_eq!(rig.writer.status.get(), None);
        rig.writer.unsynced = Instant::now().checked_sub(SYNC_INTERVAL);
        rig.writer.sync_if_due();
        fs::remove_dir_all(rig.logs()).expect("change the files");
    }
}

#[test]
fn a_link_in_the_place_of_the_log_is_trouble() {
    let mut rig = rig();
    fs::create_dir(rig.logs()).expect("change the files");
    let link = rig.logs().join("sdr-rs.log");
    std::os::unix::fs::symlink(rig.temp.path().join("other"), &link).expect("change the files");
    rig.offer(&["a"]);
    rig.write_one();
    assert_eq!(rig.warnings().len(), 1);
    assert_eq!(rig.writer.status.get(), Some(Trouble::InTheWay));
    fs::remove_file(link).expect("change the files");
    rig.write_one();
    assert_eq!(rig.text(), "a\n");
}

/// The line of the loss is in the file, and the roll after it fails.
#[test]
fn a_loss_is_told_once_if_the_line_after_it_has_to_wait() {
    let mut rig = rig();
    let loss = line::of_loss(3);
    rig.writer.limits.file_bytes = loss.len() as u64;
    assert!(rig.writer.is_open());
    rig.writer.pending = Some(Entry {
        line: "a\n".to_owned(),
        lost: 3,
    });
    let set_mode = |mode| {
        let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
        fs::set_permissions(rig.temp.path().join("logs"), mode).expect("change the files");
    };
    set_mode(0o500);
    rig.writer.write_pending();
    assert_eq!(rig.warnings().len(), 1, "a user that no mode stops?");
    assert_eq!(rig.writer.status.get(), Some(Trouble::NotAllowed));
    assert!(rig.writer.is_open());
    assert_eq!(rig.text(), "a\n");
    let files = fs::read_dir(rig.logs()).expect("the folder").flatten();
    let all: String = files
        .filter_map(|file| fs::read_to_string(file.path()).ok())
        .collect();
    assert_eq!(all.matches("lost=3").count(), 1, "{all}");
}

#[test]
fn a_writer_that_waits_for_its_next_try_ends_at_once() {
    let rig = rig();
    fs::write(rig.logs(), "in the way").expect("change the files");
    let warnings = Arc::clone(&rig.warnings);
    let handle = rig.writer.spawn().expect("a thread");
    wait_for("the warning", || {
        !warnings.lock().expect("no panic").is_empty()
    });
    let start = Instant::now();
    handle.finish(DEADLINE);
    assert!(
        start.elapsed() < RETRY_INTERVAL / 2,
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn a_flush_ends_when_the_lines_before_it_are_in_the_file() {
    let rig = rig();
    let file = rig.logs().join("sdr-rs.log");
    let handle = rig.writer.spawn().expect("a thread");
    for n in 1..=3 {
        for _ in 0..100 {
            rig.queue.offer("x\n".to_owned());
        }
        assert!(handle.flusher().flush(DEADLINE));
        let text = fs::read_to_string(&file).expect("a log file");
        assert_eq!(text.len(), n * 200);
    }
    handle.finish(DEADLINE);
    assert!(!handle.flusher().flush(DEADLINE), "nobody writes");
}

#[test]
fn a_line_that_must_not_be_lost_has_a_flush_before_and_after_it() {
    let rig = rig();
    let (waker, entries) = (rig.writer.lines.waker, rig.writer.lines.entries);
    // Else the reader would wait for ever if a flush did not come.
    drop(rig.queue);
    let (steps, seen) = mpsc::channel();
    let of_reader = steps.clone();
    let reader = thread::spawn(move || {
        for message in entries.iter().take(2) {
            of_reader.send("flush").expect("the test");
            message.into_line();
        }
    });
    let thread = reader.thread().clone();
    Flusher { waker, thread }.write_through(DEADLINE, || steps.send("log").expect("the test"));
    drop(steps);
    let seen: Vec<_> = seen.iter().collect();
    assert_eq!(seen, ["flush", "log", "flush"]);
}

#[test]
fn a_flush_does_not_wait_longer_than_it_may() {
    const PATIENCE: Duration = Duration::from_millis(20);
    let rig = rig();
    let flusher = |thread| Flusher {
        waker: rig.writer.lines.waker.clone(),
        thread,
    };
    let other = thread::spawn(|| ()).thread().clone();
    let start = Instant::now();
    // Nobody reads the queue, which has room first and then has none.
    assert!(!flusher(other.clone()).flush(PATIENCE));
    for _ in 0..QUEUE_LINES {
        rig.queue.offer("x\n".to_owned());
    }
    assert!(!flusher(other).flush(PATIENCE));
    assert!(start.elapsed() < DEADLINE / 2);
    // The thread that writes cannot wait for itself.
    let start = Instant::now();
    assert!(!flusher(thread::current()).flush(DEADLINE));
    assert!(start.elapsed() < DEADLINE / 2);
}

#[test]
fn a_writer_that_panics_says_that_the_log_has_ended() {
    let Rig {
        temp, mut writer, ..
    } = rig();
    fs::write(temp.path().join("logs"), "in the way").expect("change the files");
    writer.warn = Box::new(|_| std::panic::resume_unwind(Box::new("for the test")));
    let status = writer.status.clone();
    writer.spawn().expect("a thread").finish(DEADLINE);
    assert_eq!(status.get(), Some(Trouble::Ended));
}
