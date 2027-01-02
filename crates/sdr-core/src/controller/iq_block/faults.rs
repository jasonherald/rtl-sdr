//! Warnings that can come with every block. Each kind has a limit, or one
//! fault would push everything else out of the log file.

use std::fmt::Display;
use std::time::Instant;

use sdr_types::diag::RateLimit;

/// The most lines of one kind in one window of the limit.
const MAX_LINES: u32 = 1;

/// One kind of fault.
pub(in crate::controller) struct Fault {
    what: &'static str,
    limit: RateLimit,
}

impl Fault {
    const fn new(what: &'static str) -> Self {
        Self {
            what,
            limit: RateLimit::per_window(MAX_LINES),
        }
    }

    /// `suppressed` is how many had no line since the last one.
    pub(in crate::controller) fn warn(&mut self, now: Instant, error: impl Display) {
        if let Some(suppressed) = self.limit.admit(now) {
            tracing::warn!(suppressed, "{}: {error}", self.what);
        }
    }
}

pub(in crate::controller) struct Faults {
    pub(super) frontend: Fault,
    pub(super) vfo: Fault,
    pub(super) radio: Fault,
    pub(in crate::controller) apt: Fault,
    pub(in crate::controller) wefax: Fault,
    pub(in crate::controller) scanner_tick: Fault,
}

impl Faults {
    pub(super) const fn new() -> Self {
        Self {
            frontend: Fault::new("frontend processing error"),
            vfo: Fault::new("VFO processing error"),
            radio: Fault::new("radio processing error"),
            apt: Fault::new("APT decode failed"),
            wefax: Fault::new("WEFAX decode failed"),
            scanner_tick: Fault::new("scanner sample tick skipped"),
        }
    }
}
