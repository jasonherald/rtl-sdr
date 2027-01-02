//! A panic that ends the process, in a process of its own.

use std::fs::File;
use std::path::Path;
use std::process::Command;

use sdr_log::{LogControl, install};

/// Has the directory of the log for the process that panics.
const DIR: &str = "SDR_LOG_PANIC_TEST_DIR";

/// Linux has the program of each process here.
const THIS_PROGRAM: &str = "/proc/self/exe";

/// More than wait for the disk.
const TOO_MANY: usize = 5000;

/// The hook that was there before. Here it ends the process, as a panic in a
/// callback from C does after the hook, but without a core dump.
const EXIT_CODE: i32 = 42;

#[test]
fn a_panic_is_in_the_file_when_the_process_ends() {
    if let Some(dir) = std::env::var_os(DIR) {
        panic_with_a_full_queue(Path::new(&dir));
    }
    let temp = tempfile::tempdir().expect("a directory");
    let child = Command::new(THIS_PROGRAM)
        .env(DIR, temp.path())
        .args(["--exact", "a_panic_is_in_the_file_when_the_process_ends"])
        .output()
        .expect("a process");
    assert_eq!(child.status.code(), Some(EXIT_CODE), "{child:?}");

    let text = std::fs::read_to_string(temp.path().join("sdr-rs.log")).expect("a log file");
    let last = text.lines().last().expect("lines");
    assert!(
        last.contains(" ERROR sdr_log: panic: no number: "),
        "{last}"
    );
    assert!(last.contains("thread=\"worker\""), "{last}");
    assert!(
        last.contains("location=crates/sdr-log/tests/panic.rs:"),
        "{last}"
    );
    assert!(
        text.contains("lines are missing here"),
        "the queue was not full"
    );
}

fn panic_with_a_full_queue(dir: &Path) -> ! {
    std::panic::set_hook(Box::new(|_| std::process::exit(EXIT_CODE)));
    let lock = File::create(dir.join("sdr-rs.lock")).expect("a lock file");
    lock.try_lock().expect("the lock");
    let guard = install(&LogControl::new(dir, false)).expect("the first log");
    guard.log_panics();
    for n in 0..TOO_MANY {
        tracing::info!(n, "line");
    }
    drop(lock);
    let worker = std::thread::Builder::new().name("worker".to_owned());
    let worker = worker
        .spawn(|| "x".parse::<u8>().expect("no number"))
        .expect("a thread");
    let _ = worker.join();
    unreachable!("the hook has ended the process")
}
