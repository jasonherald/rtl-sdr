//! What the adapter writes to the log. The texts for the user leave the
//! driver's own error out (#1095), so the log is where it stays.

use crate::failure::Failure;
use crate::{SourceError, scanned};
use libairspy_rs::{Error, TransferError};
use std::cell::RefCell;
use std::fmt::{self, Write as _};
use std::sync::Once;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

thread_local! {
    /// The lines of the [`logged`] call that runs on this thread, if one
    /// does.
    static LINES: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

/// Hands every event to the [`logged`] call of its thread. It is the
/// subscriber of the whole test binary. `tracing` keeps one answer for
/// each call site on whether anybody listens, so a subscriber of one
/// thread alone would miss an event whose call site another thread
/// reached first.
struct Recorder;

impl Subscriber for Recorder {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        LINES.with_borrow_mut(|lines| {
            if let Some(lines) = lines {
                let mut line = Line(format!("{}", event.metadata().level()));
                event.record(&mut line);
                lines.push(line.0);
            }
        });
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

/// One event as its level and then ` name=value` for each field.
struct Line(String);

impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        // Writing to a `String` cannot fail.
        let _ = write!(self.0, " {}={value:?}", field.name());
    }
}

/// Run `run` and return its result with the lines that it logged on this
/// thread.
pub(crate) fn logged<T>(run: impl FnOnce() -> T) -> (T, Vec<String>) {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        tracing::subscriber::set_global_default(Recorder)
            .expect("no other subscriber in this test binary");
    });
    LINES.set(Some(Vec::new()));
    let result = run();
    (result, LINES.take().unwrap_or_default())
}

#[test]
fn a_failed_unit_scan_reads_plainly_and_keeps_the_drivers_text_in_the_log() {
    let (scan, lines) = logged(|| scanned(Err(Error::NotFound)));
    let error = scan.expect_err("the scan failed");
    assert_eq!(error.to_string(), "No Airspy found. Check the USB cable");
    assert_eq!(
        lines,
        [
            "WARN message=Airspy unit scan failed error=AIRSPY_ERROR_NOT_FOUND (-5): device not found"
        ]
    );
}

#[test]
fn a_unit_scan_that_works_passes_its_serials_on_and_logs_nothing() {
    let (scan, lines) = logged(|| scanned(Ok(vec![1, 2])));
    assert_eq!(scan.expect("the scan worked"), [1, 2]);
    assert!(lines.is_empty(), "{lines:?}");
}

/// The text has the cause in plain words. Which request failed, and with
/// which error of the driver, is in the log.
#[test]
fn a_failure_keeps_the_drivers_error_in_the_log_and_out_of_its_text() {
    let stalled = Failure::Start(Error::from(TransferError::Stall));
    let (error, lines) = logged(|| SourceError::from(stalled));
    let text = "Could not start reception: endpoint stalled";
    assert_eq!(error.to_string(), format!("device open failed: {text}"));
    assert_eq!(
        lines,
        [format!(
            "WARN message=Airspy: {text} detail=Start(Transfer(Stall))"
        )]
    );
}

/// Only the thread that asked gets the lines, and only while it asks.
#[test]
fn only_the_lines_of_the_calling_thread_are_kept_and_only_during_the_call() {
    let ((), lines) = logged(|| {
        tracing::info!("here");
        std::thread::spawn(|| tracing::info!("elsewhere"))
            .join()
            .expect("the other thread logs");
    });
    assert_eq!(lines, ["INFO message=here"]);
    assert!(LINES.with_borrow(Option::is_none));
}
