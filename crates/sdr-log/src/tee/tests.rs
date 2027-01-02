use super::*;
use crate::LogControl;
use crate::queue::Lines;
use crate::queue::Message;
use std::io;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use tracing::{debug, enabled, error, info, info_span, trace, warn};
use tracing_log::log;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;

const NONE: [&str; 0] = [];

/// Stands for the standard output.
#[derive(Clone, Default)]
struct Shown(Arc<Mutex<Vec<u8>>>);

impl io::Write for Shown {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("no panic").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Shown {
    type Writer = Self;

    fn make_writer(&'a self) -> Self {
        self.clone()
    }
}

impl Shown {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().expect("no panic").clone()).expect("text")
    }
}

/// As `fmt::init` makes it, but for the time and the place.
fn console(rust_log: &str, shown: &Shown) -> impl Subscriber + Send + Sync + use<> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new(rust_log))
        .with_writer(shown.clone())
        .with_ansi(true)
        .without_time()
        .finish()
}

struct Logs {
    control: LogControl,
    lines: Lines,
    shown: Shown,
}

impl Logs {
    /// The lines of the file since the last call, without their times.
    fn file(&self) -> Vec<String> {
        let entries = self.lines.entries.try_iter().filter_map(Message::into_line);
        let text = |line: &str| line.split_once(' ').expect("a time").1.trim().to_owned();
        entries.map(|entry| text(&entry.line)).collect()
    }
}

/// Run `events` with `subscriber`, one test at a time. `tracing` keeps for each
/// line whether anybody wants it. While only one subscriber is alive, the first
/// use of a line sets that without a lock, and can undo the answer of a
/// subscriber that another thread has made meanwhile.
fn listen(subscriber: impl Subscriber + Send + Sync + 'static, events: impl FnOnce()) {
    static ALONE: Mutex<()> = Mutex::new(());
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    tracing::subscriber::with_default(subscriber, events);
}

fn run(rust_log: &str, debug: bool, run: impl FnOnce(&Logs)) {
    let control = LogControl::new(Path::new("unused"), debug);
    let shown = Shown::default();
    let (queue, lines) = Queue::new();
    let filter = FileFilter::new(Arc::clone(&control.debug));
    let tee = Tee::new(console(rust_log, &shown), filter, queue);
    let logs = Logs {
        control,
        lines,
        shown,
    };
    listen(tee, || run(&logs));
}

fn of_log_crate(level: log::Level, target: &str) {
    let text = format_args!("by log");
    let record = log::Record::builder()
        .level(level)
        .target(target)
        .args(text)
        .build();
    tracing_log::format_trace(&record).expect("a line");
}

/// Events of each level, in and out of spans, and questions without a line.
fn everything() {
    let _span = info_span!("outer", channel = 3).entered();
    error!("e");
    warn!(count = 1, text = "t", "w");
    let _quiet = tracing::debug_span!(target: "other", "inner", x = 1).entered();
    info!("i");
    let _ = enabled!(target: diag::SCAN, tracing::Level::DEBUG);
    error!("after a question");
    debug!(target: diag::SCAN, freq_hz = 5, "d");
    debug!("d of a module");
    trace!(target: diag::SCAN, "t");
    of_log_crate(log::Level::Warn, "usb");
    of_log_crate(log::Level::Debug, "usb");
}

#[test]
fn the_standard_output_is_what_it_was_without_the_file() {
    let filters = [
        "",
        "off",
        "warn",
        "info",
        "info,diag=debug",
        "debug",
        "trace",
        "error,usb=debug",
        "error,[outer]=trace",
        "error,[outer{channel=3}]=debug",
    ];
    for rust_log in filters {
        let before = Shown::default();
        listen(console(rust_log, &before), everything);
        for debug in [false, true] {
            run(rust_log, debug, |logs| {
                everything();
                assert_eq!(logs.shown.text(), before.text(), "{rust_log}, {debug}");
            });
        }
    }
}

#[test]
fn the_file_is_the_same_for_every_filter_of_the_standard_output() {
    const INFO: [&str; 5] = [
        "ERROR sdr_log::tee::tests: e",
        "WARN sdr_log::tee::tests: w count=1 text=\"t\"",
        "INFO sdr_log::tee::tests: i",
        "ERROR sdr_log::tee::tests: after a question",
        "WARN usb: by log",
    ];
    for rust_log in ["", "off", "info", "trace"] {
        run(rust_log, false, |logs| {
            everything();
            assert_eq!(logs.file(), INFO, "{rust_log}");
            logs.control.set_debug(true);
            everything();
            let mut with_debug = INFO.to_vec();
            with_debug.insert(4, "DEBUG diag::scan: d freq_hz=5");
            assert_eq!(logs.file(), with_debug, "{rust_log}");
        });
    }
}

/// One line of code, so that it has been refused before.
fn scanned() -> bool {
    debug!(target: diag::SCAN, "scanned");
    enabled!(target: diag::SCAN, tracing::Level::DEBUG)
}

#[test]
fn the_switch_takes_effect_at_once_in_both_directions() {
    run("", false, |logs| {
        assert!(!scanned());
        logs.control.set_debug(true);
        assert!(logs.control.is_debug());
        assert!(scanned());
        assert_eq!(logs.file(), ["DEBUG diag::scan: scanned"]);
        logs.control.set_debug(false);
        assert!(!scanned());
        assert_eq!(logs.file(), NONE);
        assert_eq!(logs.shown.text(), "");
    });
}

#[test]
fn a_switch_that_is_on_at_the_start_holds_from_the_first_line() {
    run("", true, |logs| {
        scanned();
        assert_eq!(logs.file().len(), 1);
    });
}

#[test]
fn only_the_diagnostic_targets_get_debug() {
    for target in ["diag", "diag::scan", "diag::scan::more"] {
        assert!(is_diagnostic(target), "{target}");
    }
    for target in ["diagnostics", "sdr_core::diag", "dia", ""] {
        assert!(!is_diagnostic(target), "{target}");
    }
}
