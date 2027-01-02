//! The log of a whole process, which is why this test is alone in its file.

use sdr_log::{LogControl, install};

const SCAN: &str = sdr_types::diag::SCAN;

#[test]
fn the_log_of_a_process_is_in_its_file_once_it_ends() {
    let temp = tempfile::tempdir().expect("a directory");
    let control = LogControl::new(temp.path(), true);
    let guard = install(&control).expect("the first log");
    tracing::info!("sdr-rs starting");
    tracing::debug!(target: SCAN, "first");
    control.set_debug(false);
    tracing::debug!(target: SCAN, "off");
    control.clone().set_debug(true);
    std::thread::spawn(|| tracing::debug!(target: SCAN, "on again"))
        .join()
        .expect("the other thread");
    assert!(install(&control).is_err(), "there is one already");
    drop(guard);
    tracing::info!("after the end");

    let text = std::fs::read_to_string(temp.path().join("sdr-rs.log")).expect("a log file");
    let message = |line: &str| line.rsplit_once(": ").expect("a message").1.to_owned();
    let messages: Vec<_> = text.lines().map(message).collect();
    assert_eq!(messages, ["sdr-rs starting", "first", "on again"]);
}
