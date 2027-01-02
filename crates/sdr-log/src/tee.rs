//! Hands each event to the standard output and to the log file, each with a
//! filter of its own.
//!
//! The filters of single layers in `tracing-subscriber` are not used. They
//! keep the answer to a bare `enabled!` in the thread, and apply it to the
//! next event there, whatever that is. The app asks `enabled!` often without
//! a line after it, and would lose warnings. So the subscriber of the
//! standard output stays whole, and is asked for each event what it wants.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sdr_types::diag;
use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::Interest;
use tracing::{Dispatch, Event, Metadata, Subscriber};
use tracing_core::span::Current;
use tracing_log::NormalizeEvent;

use crate::line;
use crate::queue::Queue;

/// What the file gets: `info`, and with the switch also `diag=debug`.
pub(crate) struct FileFilter {
    debug: Arc<AtomicBool>,
}

impl FileFilter {
    pub(crate) fn new(debug: Arc<AtomicBool>) -> Self {
        Self { debug }
    }

    /// The most that the file gets from a diagnostic target.
    fn of_diagnostics(&self) -> LevelFilter {
        if self.debug.load(Ordering::Relaxed) {
            LevelFilter::DEBUG
        } else {
            LevelFilter::INFO
        }
    }

    fn wants(&self, metadata: &Metadata<'_>) -> bool {
        // Without this the standard output would have spans that its own
        // filter has refused. A bare `enabled!` is neither span nor event.
        if metadata.is_span() {
            return false;
        }
        let most = if is_diagnostic(metadata.target()) {
            self.of_diagnostics()
        } else {
            LevelFilter::INFO
        };
        *metadata.level() <= most
    }
}

fn is_diagnostic(target: &str) -> bool {
    target
        .strip_prefix(diag::ROOT)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
}

/// The subscriber of the app.
pub(crate) struct Tee<S> {
    console: S,
    filter: FileFilter,
    queue: Queue,
}

impl<S> Tee<S> {
    pub(crate) fn new(console: S, filter: FileFilter, queue: Queue) -> Self {
        Self {
            console,
            filter,
            queue,
        }
    }
}

impl<S: Subscriber> Subscriber for Tee<S> {
    fn register_callsite(&self, metadata: &'static Metadata<'static>) -> Interest {
        let console = self.console.register_callsite(metadata);
        if self.filter.wants(metadata) {
            Interest::always()
        } else {
            console
        }
    }

    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.filter.wants(metadata) || self.console.enabled(metadata)
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        let console = self.console.max_level_hint()?;
        Some(console.max(self.filter.of_diagnostics()))
    }

    fn event(&self, event: &Event<'_>) {
        // A line of the `log` crate has its level and target in its fields.
        let normalized = event.normalized_metadata();
        let metadata = normalized.as_ref().unwrap_or_else(|| event.metadata());
        if self.filter.wants(metadata) {
            self.queue.offer(line::of_event(event));
        }
        // Last, as it can wait for whoever reads the standard output.
        if self.console.enabled(metadata) && self.console.event_enabled(event) {
            self.console.event(event);
        }
    }

    // The file has no spans. The rest is for the standard output alone.

    fn on_register_dispatch(&self, subscriber: &Dispatch) {
        self.console.on_register_dispatch(subscriber);
    }

    fn new_span(&self, span: &Attributes<'_>) -> Id {
        self.console.new_span(span)
    }

    fn record(&self, span: &Id, values: &Record<'_>) {
        self.console.record(span, values);
    }

    fn record_follows_from(&self, span: &Id, follows: &Id) {
        self.console.record_follows_from(span, follows);
    }

    fn enter(&self, span: &Id) {
        self.console.enter(span);
    }

    fn exit(&self, span: &Id) {
        self.console.exit(span);
    }

    fn clone_span(&self, id: &Id) -> Id {
        self.console.clone_span(id)
    }

    fn try_close(&self, id: Id) -> bool {
        self.console.try_close(id)
    }

    fn current_span(&self) -> Current {
        self.console.current_span()
    }
}

#[cfg(test)]
mod tests;
