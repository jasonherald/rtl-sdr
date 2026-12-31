//! For tests: the log lines that a piece of code writes.
//!
//! Two limits:
//!
//! - Of the filter only its targets and levels count, as in
//!   `info,diag=debug`. A capture asks `EnvFilter::enabled` alone, so a
//!   directive for a span or a field does not do what it does in `RUST_LOG`.
//! - The first capture of a test binary installs its subscriber. The test
//!   harness has no hook that runs before the tests, so it cannot be
//!   installed earlier. `tracing` settles a call site that is reached before
//!   then as "never", so every capture starts by asking about all of them
//!   again. What remains is a thread that is inside the registration of a
//!   call site while the subscriber is installed. It can still store its
//!   "never" afterwards, and that one call site is then off until the next
//!   capture starts.

use std::cell::RefCell;
use std::fmt;
use std::sync::Once;

use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::Interest;
use tracing::{Event, Level, Metadata, Subscriber};
use tracing_subscriber::layer::{Layered, SubscriberExt};
use tracing_subscriber::{EnvFilter, Registry, registry};

/// One log line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub level: Level,
    pub target: String,
    pub message: String,
    /// Each other field's name and value, in the order of the line.
    pub fields: Vec<(&'static str, String)>,
}

impl LogLine {
    /// The value of the field `name`, if the line has it.
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&str> {
        let found = self.fields.iter().find(|(field, _)| *field == name);
        found.map(|(_, value)| value.as_str())
    }
}

impl Visit for LogLine {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.record_debug(field, &format_args!("{value}"));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let value = format!("{value:?}");
        if field.name() == "message" {
            self.message = value;
        } else {
            self.fields.push((field.name(), value));
        }
    }
}

/// What the [`capture`] of one thread listens to, and what it has heard.
struct Capture {
    /// Only asked whether it enables a line. It is no thread's subscriber.
    filter: Layered<EnvFilter, Registry>,
    lines: Vec<LogLine>,
}

thread_local! {
    static RUNNING: RefCell<Option<Capture>> = const { RefCell::new(None) };
}

/// The one subscriber of the test binary. It asks the calling thread's
/// capture about every line, and hears nothing where none runs.
struct Recorder;

impl Subscriber for Recorder {
    /// `tracing` keeps this answer for the call site. "Sometimes" makes it
    /// ask [`Self::enabled`] each time, on the thread that writes the line.
    fn register_callsite(&self, _: &'static Metadata<'static>) -> Interest {
        Interest::sometimes()
    }

    /// `None` would do too: `tracing` then takes every level as wanted. Any
    /// lower level would drop lines before a capture is asked about them.
    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(LevelFilter::TRACE)
    }

    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        let enabled = |capture: &Capture| capture.filter.enabled(metadata);
        // A thread that is ending has no capture left to ask.
        RUNNING
            .try_with(|running| running.borrow().as_ref().is_some_and(enabled))
            .unwrap_or(false)
    }

    fn event(&self, event: &Event<'_>) {
        let mut line = LogLine {
            level: *event.metadata().level(),
            target: event.metadata().target().to_owned(),
            message: String::new(),
            fields: Vec::new(),
        };
        event.record(&mut line);
        RUNNING.with_borrow_mut(|running| {
            if let Some(capture) = running {
                capture.lines.push(line);
            }
        });
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

fn install() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        let installed = tracing::subscriber::set_global_default(Recorder);
        assert!(
            installed.is_ok(),
            "this test binary has another global subscriber"
        );
    });
}

/// Ends the capture of this thread, also when its closure panics.
struct EndOnDrop;

impl Drop for EndOnDrop {
    fn drop(&mut self) {
        RUNNING.set(None);
    }
}

/// Runs `run`, and returns its result with the lines that it logged on
/// this thread and that `filter`, in the form of `RUST_LOG`, lets through.
/// Tests that run at the same time do not see each other's lines, and code
/// outside a capture finds every level off.
///
/// # Panics
///
/// If a capture already runs on this thread, or if the test binary has
/// another global subscriber.
pub fn capture<T>(filter: &str, run: impl FnOnce() -> T) -> (T, Vec<LogLine>) {
    install();
    // A call site that a thread reached before the subscriber was installed
    // has its answer from no subscriber, which is "never". Ask about all
    // again, at every capture: a "never" that was stored late is then gone
    // at the next one.
    tracing::callsite::rebuild_interest_cache();
    assert!(
        RUNNING.with_borrow(Option::is_none),
        "a capture already runs on this thread"
    );
    RUNNING.set(Some(Capture {
        filter: registry().with(EnvFilter::new(filter)),
        lines: Vec::new(),
    }));
    let _end = EndOnDrop;
    let result = run();
    let lines = RUNNING.take().map(|capture| capture.lines);
    (result, lines.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emit() {
        tracing::debug!(name = "text", count = 3, "a line");
    }

    #[test]
    fn a_line_has_its_level_target_message_and_fields() {
        let (result, lines) = capture("debug", || {
            emit();
            7
        });
        assert_eq!(result, 7);
        let [line] = <[LogLine; 1]>::try_from(lines).expect("one line");
        assert_eq!((line.level, &*line.message), (Level::DEBUG, "a line"));
        assert_eq!(line.target, module_path!());
        assert_eq!(line.field("name"), Some("text"));
        assert_eq!(line.field("count"), Some("3"));
        assert_eq!(line.field("message"), None);
    }

    fn contested() -> bool {
        tracing::debug!("contested");
        tracing::enabled!(Level::DEBUG)
    }

    /// `tracing` can keep one answer for each call site on whether anybody
    /// listens. A thread that captures nothing must not settle it.
    #[test]
    fn a_line_that_an_uncaptured_thread_reached_first_is_still_captured() {
        assert!(!contested(), "no capture runs yet");
        let (elsewhere, lines) = capture("debug", || {
            let other = std::thread::spawn(contested).join();
            assert!(contested());
            other.expect("the other thread")
        });
        assert!(!elsewhere, "the capture is of one thread");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(!contested(), "the capture has ended");
    }

    /// `tracing` drops a line above its one global level before it asks.
    #[test]
    fn the_filter_of_the_capture_alone_decides_the_level() {
        let emit = || tracing::trace!("fine");
        let captures = ["warn", "trace", "off"].map(|filter| capture(filter, emit).1.len());
        assert_eq!(captures, [0, 1, 0]);
        assert_eq!(LevelFilter::current(), LevelFilter::TRACE);
    }

    #[test]
    #[should_panic(expected = "a capture already runs on this thread")]
    fn a_capture_inside_a_capture_is_refused() {
        capture("debug", || capture("debug", emit));
    }

    #[test]
    fn a_capture_that_panicked_leaves_the_thread_free_for_the_next() {
        let failed = std::panic::catch_unwind(|| capture("debug", || assert!(!contested())));
        assert!(failed.is_err());
        assert!(!contested());
        assert_eq!(capture("debug", emit).1.len(), 1);
    }
}
