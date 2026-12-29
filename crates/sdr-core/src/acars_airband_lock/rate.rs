//! Which source rate the airband lock asks a receiver for.

use super::{ACARS_SOURCE_RATE_HZ, AcarsRegion};
use crate::messages::SourceType;

/// Share of an Airspy's Nyquist band that arrives flat and free of images.
///
/// The driver makes IQ out of real samples with a 47-tap half-band filter
/// and keeps every second sample. A signal near the edge of the band meets
/// the filter's skirt: it is attenuated, and a copy of it appears mirrored
/// on the other side of the centre, barely reduced. From the filter's
/// taps, up to 85 % of Nyquist the gain is flat and the copy is at least
/// 60 dB down. At 88 % the copy is 37 dB down, and at 97 % the signal has
/// lost 3 dB and the copy is only 7 dB below it.
pub const AIRSPY_CLEAN_NYQUIST_FRACTION: f64 = 0.85;

/// How far a rate may sit from a whole multiple of the decoder's channel
/// rate, in multiples. The decoder's bank applies the same limit.
const WHOLE_MULTIPLE_TOLERANCE: f64 = 1e-6;

/// The source rate the lock asks the receiver for.
///
/// An Airspy offers a short table of rates. The lock takes the lowest one
/// that keeps every channel of `region` inside the clean part of the band
/// (see [`AIRSPY_CLEAN_NYQUIST_FRACTION`]). For the US channels that is
/// 10 Msps on an R2 and 3 Msps on a Mini; for Europe's, each receiver's
/// lowest rate. When no rate is wide enough it takes the widest.
///
/// [`ACARS_SOURCE_RATE_HZ`] is the answer for an RTL-SDR: the limit above
/// describes the Airspy driver's filter, and an RTL-SDR has little faster
/// to offer. It is also the answer for an Airspy that is not open and so
/// has not reported its table. The lock asks again once it is open.
#[must_use]
pub fn lock_rate_hz(source_type: SourceType, rates_hz: &[f64], region: &AcarsRegion) -> f64 {
    if source_type != SourceType::Airspy {
        return ACARS_SOURCE_RATE_HZ;
    }
    let reach_hz = reach_hz(region);
    let decodable = || rates_hz.iter().copied().filter(|&hz| decoder_divides(hz));
    decodable()
        .filter(|rate_hz| reach_hz <= AIRSPY_CLEAN_NYQUIST_FRACTION * rate_hz / 2.0)
        .min_by(f64::total_cmp)
        .or_else(|| decodable().max_by(f64::total_cmp))
        .unwrap_or(ACARS_SOURCE_RATE_HZ)
}

/// Distance from the lock's centre to its farthest channel.
fn reach_hz(region: &AcarsRegion) -> f64 {
    let center_hz = region.center_hz();
    region
        .channels()
        .iter()
        .map(|channel_hz| (channel_hz - center_hz).abs())
        .fold(0.0, f64::max)
}

/// Whether the decoder can build its channel bank at `rate_hz`, which
/// takes a whole number of source samples per channel sample.
fn decoder_divides(rate_hz: f64) -> bool {
    let samples_per_channel_sample = rate_hz / f64::from(sdr_acars::IF_RATE_HZ);
    samples_per_channel_sample.is_finite()
        && samples_per_channel_sample >= 1.0
        && samples_per_channel_sample.fract() <= WHOLE_MULTIPLE_TOLERANCE
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    use super::super::MAX_CHANNEL_SPAN_HZ;
    use super::*;

    /// The rate tables the two receivers report, in firmware order.
    const R2_RATES_HZ: [f64; 2] = [10_000_000.0, 2_500_000.0];
    const MINI_RATES_HZ: [f64; 2] = [6_000_000.0, 3_000_000.0];

    fn airspy(rates_hz: &[f64], region: &AcarsRegion) -> f64 {
        lock_rate_hz(SourceType::Airspy, rates_hz, region)
    }

    /// A two-channel region whose channels sit `reach_hz` either side of
    /// its centre.
    fn region_reaching(reach_hz: f64) -> AcarsRegion {
        let center_hz = 130_000_000.0;
        AcarsRegion::Custom(Box::new([center_hz - reach_hz, center_hz + reach_hz]))
    }

    #[test]
    fn lock_rate_keeps_channels_inside_the_filter_passband() {
        // The outer US channels are 1.2125 MHz from the centre: 97 % of
        // Nyquist at 2.5 Msps, 81 % at 3 Msps and 24 % at 10 Msps.
        assert_eq!(airspy(&R2_RATES_HZ, &AcarsRegion::Us6), 10_000_000.0);
        assert_eq!(airspy(&MINI_RATES_HZ, &AcarsRegion::Us6), 3_000_000.0);
        // Europe's are within 0.2125 MHz, clean at either receiver's
        // lowest rate.
        assert_eq!(airspy(&R2_RATES_HZ, &AcarsRegion::Europe), 2_500_000.0);
        assert_eq!(airspy(&MINI_RATES_HZ, &AcarsRegion::Europe), 3_000_000.0);
    }

    #[test]
    fn the_widest_custom_region_takes_the_r2_to_its_full_rate() {
        let widest = region_reaching(MAX_CHANNEL_SPAN_HZ / 2.0);
        assert_eq!(airspy(&R2_RATES_HZ, &widest), 10_000_000.0);
        assert_eq!(airspy(&MINI_RATES_HZ, &widest), 3_000_000.0);
    }

    #[test]
    fn the_low_rate_is_kept_up_to_the_edge_of_the_clean_band() {
        // 85 % of Nyquist at 2.5 Msps is 1.0625 MHz.
        assert_eq!(
            airspy(&R2_RATES_HZ, &region_reaching(1_050_000.0)),
            2_500_000.0
        );
        assert_eq!(
            airspy(&R2_RATES_HZ, &region_reaching(1_075_000.0)),
            10_000_000.0
        );
    }

    #[test]
    fn the_lowest_clean_rate_wins_in_any_table_order() {
        assert_eq!(
            airspy(&[2_500_000.0, 10_000_000.0], &AcarsRegion::Us6),
            10_000_000.0
        );
        let three = [10_000_000.0, 3_000_000.0, 6_000_000.0];
        assert_eq!(airspy(&three, &AcarsRegion::Us6), 3_000_000.0);
    }

    #[test]
    fn rtl_sdr_keeps_the_fixed_rate() {
        for rates_hz in [&R2_RATES_HZ[..], &[]] {
            let rate_hz = lock_rate_hz(SourceType::RtlSdr, rates_hz, &AcarsRegion::Us6);
            assert_eq!(rate_hz, ACARS_SOURCE_RATE_HZ);
        }
    }

    #[test]
    fn an_airspy_that_has_not_reported_its_rates_gets_the_fixed_rate() {
        assert_eq!(airspy(&[], &AcarsRegion::Us6), ACARS_SOURCE_RATE_HZ);
    }

    #[test]
    fn with_no_clean_rate_the_widest_one_is_used() {
        // None of these holds the US channels, and none is the fixed
        // rate, so the answer can only come from the table.
        let narrow = [1_250_000.0, 2_000_000.0, 625_000.0];
        assert_eq!(airspy(&narrow, &AcarsRegion::Us6), 2_000_000.0);
    }

    #[test]
    fn rates_the_decoder_cannot_divide_are_passed_over() {
        // 10.001 Msps is not a whole multiple of the decoder's 12.5 kHz
        // channel rate, so no bank can be built at it.
        let odd_top = [10_001_000.0, 6_000_000.0];
        assert_eq!(airspy(&odd_top, &AcarsRegion::Us6), 6_000_000.0);
        let unusable = [10_001_000.0, f64::NAN, f64::INFINITY, 0.0, -2_500_000.0];
        assert_eq!(airspy(&unusable, &AcarsRegion::Us6), ACARS_SOURCE_RATE_HZ);
    }
}
