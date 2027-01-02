//! How much of a capture the receiver passes evenly.
//!
//! The filters of a receiver fall off before the edges of its capture. A
//! channel there loses sensitivity. With a manual squelch, which is an
//! absolute level, it loses the whole drop.

use crate::controller::SourceType;

/// Airspy R2 at 2.5 MS/s, from 33 s of noise at a fixed gain, in dB against
/// the center: within about 1 up to 0.7 MHz on both sides (with a hump of
/// +1.5 at +0.6), -2.5 at -0.8, -6 at +0.8, -7 to -9 at 0.9 on both sides,
/// and -9 or less from 1.0 on. A signal at +0.825 read 9 dB less than one
/// near the center.
///
/// Its 10 MS/s and the rates of an RTL-SDR have not been measured.
const MEASURED: [Measured; 1] = [Measured {
    source: SourceType::Airspy,
    rate_hz: 2_500_000,
    even_hz: 700_000,
}];

struct Measured {
    source: SourceType,
    rate_hz: u32,
    /// To each side of the center.
    even_hz: u32,
}

/// The guard at each edge for the windows of a bookmark scan. Without a
/// measurement it is `panel_guard_hz`, a tenth of the rate, which Range
/// Search uses for every receiver.
pub(super) fn guard_hz(source: SourceType, rate: f64, panel_guard_hz: u32) -> u32 {
    MEASURED
        .iter()
        .find(|m| m.source == source && f64::from(m.rate_hz).to_bits() == rate.to_bits())
        .map_or(panel_guard_hz, |m| m.rate_hz / 2 - m.even_hz)
}
