//! What the diagnostic log lines share: their targets, their limit, and
//! when a squelch gate gets one.
//!
//! Every target starts with `diag`, which no crate's name does, so
//! `RUST_LOG=info,diag=debug` adds these lines and no others.

use std::time::{Duration, Instant};

mod health;
pub use health::{
    HEALTH_JUMP_DB, HEALTH_MEASURE_INTERVAL, HEALTH_STALL, HEALTH_SUMMARY_INTERVAL, HealthLevels,
    HealthLine, HealthLog, MAX_JUMP_LINES_PER_WINDOW,
};

/// What every target here starts with.
pub const ROOT: &str = "diag";

/// A squelch gate opens or closes, or starts or stops gating.
pub const GATE: &str = "diag::gate";

/// The receiver's level, gate and losses while it plays.
pub const HEALTH: &str = "diag::health";

/// What a scan does: each visit to a channel, each stop, and why.
pub const SCAN: &str = "diag::scan";

/// The life of the source: each setting it takes, and each loss and return
/// of its stream.
pub const SOURCE: &str = "diag::source";

/// The decoders: the locks they put on the receiver, and what came out.
pub const DECODE: &str = "diag::decode";

/// What was lost on the way to the speaker, the transcription and the taps.
pub const AUDIO: &str = "diag::audio";

/// A command that the engine refuses.
pub const COMMAND: &str = "diag::command";

/// The most lines that one gate writes in one window of a [`RateLimit`].
/// Two windows can meet, so nearly twice as many can come close together.
pub const MAX_GATE_LINES_PER_WINDOW: u32 = 5;

/// The length of a [`RateLimit`]'s window.
const LIMIT_WINDOW: Duration = Duration::from_secs(1);

/// A value for a log line, to two decimals. An `f32` would otherwise be
/// written with the digits of its nearest `f64`.
#[must_use]
pub fn hundredths(value: f32) -> f64 {
    const STEPS: f64 = 100.0;
    (f64::from(value) * STEPS).round() / STEPS
}

/// The host of a network address as the user typed it, without what stands
/// before the last `@`: that can be a user name and a password. For every
/// line and every error that names an address. A `%40` is no `@` here: in an
/// IPv6 address it is a zone.
#[must_use]
pub fn address_host(address: &str) -> &str {
    address.rsplit_once('@').map_or(address, |(_, host)| host)
}

/// The `transition` and `suppressed` of a gate line.
pub type GateLine = (&'static str, u64);

/// Decides when a squelch gate gets a line.
///
/// - `gating_on`, `gating_off`: the gate starts or stops gating. A gate that
///   does not gate lets everything through.
/// - `open`, `closed`: an edge of a gate that gates. A gate is closed when
///   it starts to gate, so a `gating_on` with no `open` after it means
///   closed, whatever came before.
/// - `still_open`, `still_closed`, or `gating_off` again: the state after
///   lines were suppressed, once their window is over.
#[derive(Debug)]
pub struct GateLog {
    /// `None` before the first block of a gate that starts silently.
    gating: Option<bool>,
    open: bool,
    limit: RateLimit,
}

impl GateLog {
    /// For a gate that does not gate yet: the first block of one that does
    /// is a `gating_on`.
    #[must_use]
    pub const fn not_gating() -> Self {
        Self {
            gating: Some(false),
            open: false,
            limit: RateLimit::per_window(MAX_GATE_LINES_PER_WINDOW),
        }
    }

    /// For a gate that is set up before its first block, as each channel
    /// path of a cluster scan is. How it starts is no change.
    #[must_use]
    pub const fn set_up_before_use() -> Self {
        Self {
            gating: None,
            ..Self::not_gating()
        }
    }

    /// Call after each block. `now` is asked only when there is something
    /// to say, and gives no time when nobody listens. Returns the lines to
    /// write, in order.
    pub fn observe(
        &mut self,
        gating: bool,
        open: bool,
        now: impl FnOnce() -> Option<Instant>,
    ) -> [Option<GateLine>; 2] {
        let switched = self.gating.replace(gating).is_some_and(|was| was != gating);
        let moved = gating && open != self.open;
        // A gate that stops gating is not open: when it gates again it
        // starts closed, and says `open` if it is.
        self.open = gating && open;
        if !(switched || moved || self.limit.is_pending()) {
            return [None; 2];
        }
        let Some(now) = now() else {
            self.limit.forget();
            return [None; 2];
        };
        let mut admit = |due, name| {
            let suppressed = if due { self.limit.admit(now) } else { None };
            suppressed.map(|suppressed| (name, suppressed))
        };
        if switched || moved {
            let switch = if gating { "gating_on" } else { "gating_off" };
            let edge = if open { "open" } else { "closed" };
            return [admit(switched, switch), admit(moved, edge)];
        }
        let state = match (gating, open) {
            (false, _) => "gating_off",
            (true, true) => "still_open",
            (true, false) => "still_closed",
        };
        let trailing = self.limit.is_over(now);
        let suppressed = if trailing {
            self.limit.admit(now)
        } else {
            None
        };
        [suppressed.map(|suppressed| (state, suppressed)), None]
    }
}

/// Lets a number of lines through in each window, and counts the rest.
///
/// A window is fixed, not sliding: it starts at the first line after the
/// last window is over, and lasts one second. No window has more than its
/// number of lines. Lines at the end of one and the start of the next can
/// come close together, so a second across both can have nearly twice as
/// many. It reads no clock: each caller passes the time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimit {
    max: u32,
    since: Option<Instant>,
    admitted: u32,
    suppressed: u64,
}

impl RateLimit {
    #[must_use]
    pub const fn per_window(max: u32) -> Self {
        Self {
            max,
            since: None,
            admitted: 0,
            suppressed: 0,
        }
    }

    /// Whether lines were suppressed since the last one that was written.
    #[must_use]
    pub fn is_pending(&self) -> bool {
        self.suppressed > 0
    }

    /// Whether a line at `now` would start a window. It also says when it is
    /// time to tell the state after a burst that was cut short.
    #[must_use]
    pub fn is_over(&self, now: Instant) -> bool {
        self.since
            .is_none_or(|at| now.saturating_duration_since(at) >= LIMIT_WINDOW)
    }

    /// Whether a line may be written at `now`. If so, how many were
    /// suppressed since the last one that was written.
    pub fn admit(&mut self, now: Instant) -> Option<u64> {
        if self.is_over(now) {
            self.since = Some(now);
            self.admitted = 0;
        }
        if self.admitted == self.max {
            self.suppressed = self.suppressed.saturating_add(1);
            return None;
        }
        self.admitted += 1;
        Some(self.take_suppressed())
    }

    /// Nobody listens. What was suppressed is old news by the time that
    /// somebody does again.
    pub fn forget(&mut self) {
        self.take_suppressed();
    }

    /// How many lines were suppressed since the last one that was written,
    /// for a line that this limit does not count.
    fn take_suppressed(&mut self) -> u64 {
        std::mem::take(&mut self.suppressed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log_capture::capture;

    #[test]
    fn the_limit_admits_its_number_in_each_window_and_then_tells_what_it_suppressed() {
        const MAX: u32 = 2;
        let start = Instant::now();
        let just_before = start + LIMIT_WINDOW.saturating_sub(Duration::from_nanos(1));
        let mut limit = RateLimit::per_window(MAX);
        let admitted =
            [start, start, start, just_before, start + LIMIT_WINDOW].map(|now| limit.admit(now));
        assert_eq!(admitted, [Some(0), Some(0), None, None, Some(2)]);
        // The count was told, and the window starts at the admitted line.
        assert_eq!(limit.admit(just_before + LIMIT_WINDOW), Some(0));
        assert_eq!(limit.admit(just_before + LIMIT_WINDOW), None);
    }

    /// A reader of the log need not look before a `gating_on`: the gate
    /// starts closed there, and says so if it is open.
    #[test]
    fn a_gate_that_starts_gating_again_while_open_says_open_again() {
        let start = Instant::now();
        let mut log = GateLog::not_gating();
        let mut step = 0;
        let mut names = |gating, open| {
            step += 1;
            let now = || Some(start + LIMIT_WINDOW * step);
            log.observe(gating, open, now)
                .map(|line| line.map(|(name, _)| name))
        };
        assert_eq!(names(true, true), [Some("gating_on"), Some("open")]);
        assert_eq!(names(false, true), [Some("gating_off"), None]);
        assert_eq!(names(true, true), [Some("gating_on"), Some("open")]);
        assert_eq!(names(false, true), [Some("gating_off"), None]);
        assert_eq!(names(true, false), [Some("gating_on"), None]);
    }

    /// Otherwise the first line after a switch of the log to `debug` would
    /// tell of a burst from before it was switched off.
    #[test]
    fn a_burst_is_forgotten_while_nobody_listens() {
        let start = Instant::now();
        let mut log = GateLog::not_gating();
        let mut observe = |open, now: Option<Instant>| log.observe(true, open, || now);
        for open in [true, false, true, false, true, false] {
            observe(open, Some(start));
        }
        assert_eq!(observe(false, None), [None; 2]);
        let later = Some(start + LIMIT_WINDOW);
        assert_eq!(observe(false, later), [None; 2]);
        assert_eq!(observe(true, later), [None, Some(("open", 0))]);
    }

    #[test]
    fn an_address_is_logged_without_what_stands_before_the_host() {
        for (address, host) in [
            ("radio.local", "radio.local"),
            ("::1", "::1"),
            ("jo@radio.local", "radio.local"),
            ("jo:p@ss@radio.local", "radio.local"),
            ("jo:pass@", ""),
            ("fe80::1%40", "fe80::1%40"),
            ("jo:p%40ss@radio.local", "radio.local"),
        ] {
            assert_eq!(address_host(address), host);
        }
    }

    /// The filter that the documentation names, against the real targets.
    #[test]
    fn one_filter_turns_on_the_diagnostic_lines_and_no_other_debug_line() {
        let emit = || {
            tracing::debug!(target: GATE, "gate");
            tracing::debug!(target: HEALTH, "health");
            tracing::debug!(target: SCAN, "scan");
            tracing::debug!(target: SOURCE, "source");
            tracing::debug!(target: DECODE, "decode");
            tracing::debug!(target: AUDIO, "audio");
            tracing::debug!(target: COMMAND, "command");
            tracing::trace!(target: GATE, "too fine");
            tracing::debug!("another module's debug line");
            tracing::info!("another module's info line");
        };
        let messages = |filter| -> Vec<String> {
            let ((), lines) = capture(filter, emit);
            lines.into_iter().map(|line| line.message).collect()
        };
        assert_eq!(
            messages("info,diag=debug"),
            [
                "gate",
                "health",
                "scan",
                "source",
                "decode",
                "audio",
                "command",
                "another module's info line"
            ]
        );
        assert_eq!(messages("info"), ["another module's info line"]);
    }
}
