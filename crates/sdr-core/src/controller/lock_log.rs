//! The log lines of the locks that ACARS and Orbcomm put on the receiver.
//! ACARS holds the source rate, the center and the decimation. Orbcomm holds
//! only the decimation.
//!
//! - `ACARS engaged` and `Orbcomm engaged`, at `info`.
//! - `ACARS disengaged` and `Orbcomm disengaged`, at `info`, with a `reason`:
//!   `command`, `source_stopped`, or `source_switch` for another kind of
//!   source. If ACARS cannot put the receiver back, an error stands in its
//!   place. Orbcomm lets go in any case, with a warning before the line.
//! - `lock set again`: Play opened the receiver under an ACARS lock that was
//!   set before, and had to tune it for the lock.
//!
//! What the values are: `rate_hz` is the rate of the source, before the
//! `decimation`. These, `center_hz` and `offset_hz` hold after the line, and
//! the ones that start with `from_` held before it. A command that a lock
//! refuses has a line of [`super::refused`].

use sdr_types::diag;

use super::DspState;
use super::health::whole;

/// What a lock can move.
#[derive(Clone, Copy)]
pub(super) struct Geometry {
    rate_hz: f64,
    center_hz: f64,
    offset_hz: f64,
    decimation: u32,
}

impl Geometry {
    pub(super) fn of(state: &DspState) -> Self {
        Self {
            rate_hz: state.sample_rate,
            center_hz: state.center_freq,
            offset_hz: state.channel.vfo_offset,
            decimation: state.frontend.decim_ratio(),
        }
    }
}

/// Call once a lock has changed. `reason` is why it was released.
pub(super) fn changed(
    state: &DspState,
    from: Geometry,
    reason: Option<&'static str>,
    message: &'static str,
) {
    let now = Geometry::of(state);
    tracing::info!(
        target: diag::DECODE,
        reason,
        rate_hz = whole(now.rate_hz),
        center_hz = whole(now.center_hz),
        offset_hz = whole(now.offset_hz),
        decimation = now.decimation,
        from_rate_hz = whole(from.rate_hz),
        from_center_hz = whole(from.center_hz),
        from_offset_hz = whole(from.offset_hz),
        from_decimation = from.decimation,
        "{message}"
    );
}

/// Call when Play has put the receiver back under the ACARS lock.
pub(super) fn set_again(state: &DspState, from: Geometry) {
    let now = Geometry::of(state);
    tracing::debug!(
        target: diag::DECODE,
        decoder = "acars",
        rate_hz = whole(now.rate_hz),
        center_hz = whole(now.center_hz),
        decimation = now.decimation,
        from_rate_hz = whole(from.rate_hz),
        from_center_hz = whole(from.center_hz),
        from_decimation = from.decimation,
        "lock set again"
    );
}
