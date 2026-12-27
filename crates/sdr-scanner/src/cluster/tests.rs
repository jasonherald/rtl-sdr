use super::*;
use crate::{ChannelKey, DEFAULT_DWELL_MS, DEFAULT_HANG_MS};
use sdr_radio::af_chain::CtcssMode;
use sdr_types::{DemodMode, NFM_MAX_BANDWIDTH, NFM_MIN_BANDWIDTH};

// Illustrative 2.5 MS/s capture with a 2 MHz usable window.
const WIDE: ClusterLimits = ClusterLimits {
    capture_rate_hz: 2_500_000,
    edge_guard_hz: 250_000,
    vfo_span_hz: 2_500_000,
    min_center_hz: 0,
    max_center_hz: u64::MAX,
};

pub(super) fn nfm(hz: u64) -> ScannerChannel {
    ScannerChannel {
        key: ChannelKey {
            name: hz.to_string(),
            frequency_hz: hz,
        },
        demod_mode: DemodMode::Nfm,
        bandwidth: 12_500.0,
        ctcss: None,
        voice_squelch: None,
        priority: 0,
        dwell_ms: DEFAULT_DWELL_MS,
        hang_ms: DEFAULT_HANG_MS,
    }
}

#[test]
fn groups_a_dense_band_and_an_outlier_without_losing_duplicate_bookmarks() {
    let mut channels = vec![nfm(460_000_000), nfm(147_650_000), nfm(146_000_000)];
    channels.extend((1..=6).map(|i| nfm(146_000_000 + i * 200_000)));
    let mut other = nfm(146_000_000);
    other.key.name = "Tone gated".into();
    other.ctcss = Some(CtcssMode::Tone(123.0));
    other.priority = 1;
    channels.push(other);

    let plan = plan_clusters(&channels, WIDE).expect("two bands");
    assert_eq!(plan.len(), 2);
    assert_eq!(plan[0].channel_indices, (1..=9).collect::<Vec<_>>());
    assert_eq!(plan[0].center_range_hz, 146_656_250..=146_993_750);
    assert_eq!(plan[0].center_hz, 146_825_000);
    assert_eq!(plan[1].channel_indices, [0]);
    assert_eq!(plan[1].center_hz, 460_000_000);
}

#[test]
fn exact_guarded_fit_splits_when_either_edge_loses_one_hz() {
    let pair = [nfm(100_000_000), nfm(101_987_500)];
    let plan = plan_clusters(&pair, WIDE).expect("exact fit");
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].center_range_hz, 100_993_750..=100_993_750);
    let narrower = ClusterLimits {
        edge_guard_hz: WIDE.edge_guard_hz + 1,
        ..WIDE
    };
    assert_eq!(plan_clusters(&pair, narrower).expect("split").len(), 2);
}

#[test]
fn decimated_audio_can_force_a_split_inside_one_display_window() {
    let pair = [nfm(144_000_000), nfm(144_065_625)];
    let decimated = ClusterLimits {
        vfo_span_hz: 78_125,
        ..WIDE
    };
    assert_eq!(plan_clusters(&pair, WIDE).expect("wide").len(), 1);
    // The two 12.5 kHz channels span exactly 78,125 Hz. Their midpoint
    // would require a half-Hz tune, which the receiver cannot request.
    assert_eq!(plan_clusters(&pair, decimated).expect("split").len(), 2);
}

#[test]
fn fixed_center_requires_the_entire_passband_even_for_fractional_widths() {
    let fixed = ClusterLimits {
        min_center_hz: 100_000_000,
        max_center_hz: 100_000_000,
        ..WIDE
    };
    let mut pair = [nfm(100_000_000), nfm(100_993_750)];
    let plan = plan_clusters(&pair, fixed).expect("fixed capture");
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].center_hz, fixed.min_center_hz);
    pair[1].bandwidth = 12_500.01;
    assert_eq!(
        plan_clusters(&pair, fixed),
        Err(ClusterPlanError::Unreachable { index: 1 })
    );
}

#[test]
fn legal_center_limits_clip_both_ends_without_wrapping() {
    let channels = [nfm(u64::MAX), nfm(0)];
    let plan = plan_clusters(&channels, WIDE).expect("independent bands");
    assert_eq!(plan[0].center_range_hz, 0..=993_750);
    assert_eq!(plan[0].center_hz, 496_875);
    assert_eq!(plan[1].center_range_hz, u64::MAX - 993_750..=u64::MAX);
    assert_eq!(plan[1].center_hz, u64::MAX - 496_875);
}

#[test]
fn no_active_bookmarks_and_no_usable_span_are_distinct() {
    assert_eq!(plan_clusters(&[], WIDE), Ok(Vec::new()));
    for limits in [
        ClusterLimits {
            capture_rate_hz: 0,
            ..WIDE
        },
        ClusterLimits {
            edge_guard_hz: WIDE.capture_rate_hz / 2,
            ..WIDE
        },
        ClusterLimits {
            edge_guard_hz: u32::MAX,
            ..WIDE
        },
        ClusterLimits {
            vfo_span_hz: 0,
            ..WIDE
        },
        ClusterLimits {
            min_center_hz: 20,
            max_center_hz: 19,
            ..WIDE
        },
    ] {
        assert_eq!(
            plan_clusters(&[], limits),
            Err(ClusterPlanError::InvalidLimits)
        );
    }
}

#[test]
fn mixed_modes_and_oversize_channels_fail_the_whole_plan_in_input_order() {
    let mut channels = [nfm(150_000_000), nfm(140_000_000), nfm(120_000_000)];
    channels[1].demod_mode = DemodMode::Am;
    channels[2].bandwidth = NFM_MAX_BANDWIDTH;
    let limits = ClusterLimits {
        vfo_span_hz: 25_000,
        ..WIDE
    };
    assert_eq!(
        plan_clusters(&channels, limits),
        Err(ClusterPlanError::UnsupportedMode { index: 1 })
    );
    channels[1].demod_mode = DemodMode::Nfm;
    assert_eq!(
        plan_clusters(&channels, limits),
        Err(ClusterPlanError::Unreachable { index: 2 })
    );
}

#[test]
fn respects_nfm_bandwidth_limits_without_clamping_invalid_inputs() {
    let mut channel = nfm(146_520_000);
    for width in [NFM_MIN_BANDWIDTH, NFM_MAX_BANDWIDTH] {
        channel.bandwidth = width;
        assert!(plan_clusters(std::slice::from_ref(&channel), WIDE).is_ok());
    }
    for width in [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        0.0,
        NFM_MIN_BANDWIDTH - 0.1,
        NFM_MAX_BANDWIDTH + 0.1,
    ] {
        channel.bandwidth = width;
        assert_eq!(
            plan_clusters(std::slice::from_ref(&channel), WIDE),
            Err(ClusterPlanError::InvalidBandwidth { index: 0 })
        );
    }
}
