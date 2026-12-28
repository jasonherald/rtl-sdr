use super::*;
use sdr_dsp::decim_taps::{DecimPlan, PLANS};

const RECEIVER: ReceiverGeometry = ReceiverGeometry {
    source_id: 1,
    min_tuner_hz: 150_000_000,
    max_tuner_hz: 150_000_000,
    converter_offset_hz: 0.0,
    capture_rate_hz: 250_000,
    decimation: 2,
};

// Evaluate each stage in its own input-rate coordinates. Starting at the
// output and dividing the angular frequency by each successive ratio
// avoids treating the entire cascade as the final 2x FIR.
fn response(plan: &DecimPlan, output_nyquist_fraction: f64) -> f64 {
    let mut omega = std::f64::consts::PI * output_nyquist_fraction;
    let mut gain = 1.0;
    for stage in plan.stages.iter().rev() {
        omega /= f64::from(u32::try_from(stage.decimation).expect("stage ratio"));
        let (mut i, mut q) = (0.0, 0.0);
        for (&tap, n) in stage.taps.iter().zip(0_u32..) {
            let (sin, cos) = (omega * f64::from(n)).sin_cos();
            i += f64::from(tap) * cos;
            q += f64::from(tap) * sin;
        }
        gain *= i.hypot(q);
    }
    gain
}

#[test]
fn usable_width_stays_within_one_db_for_every_decimator() {
    let minimum = 10_f64.powf(-1.0 / 20.0);
    for (index, plan) in PLANS.iter().enumerate() {
        let decimation = 2_u32 << index;
        let geometry = ReceiverGeometry {
            capture_rate_hz: decimation * 125_000,
            decimation,
            ..RECEIVER
        };
        let fraction =
            f64::from(geometry.vfo_span().expect("supported ratio")) / geometry.effective_rate();
        for point in 0..=1_024 {
            let position = fraction * f64::from(point) / 1_024.0;
            let gain = response(plan, position);
            assert!(
                (minimum..=1.0 / minimum).contains(&gain),
                "{decimation}x at {position}"
            );
        }
        assert!(response(plan, 1.0) < minimum);
    }
}

#[test]
fn fixed_tune_accepts_the_full_filter_only_inside_the_decimator_passband() {
    let plan = |hz| {
        let grid = RangeSettings::new(hz, hz).grid().expect("grid");
        RangePlan::new(grid, RECEIVER, &BTreeSet::new(), 150_000_000)
    };
    for sign in [-1_i64, 1] {
        let edge = 150_000_000_u64.strict_add_signed(sign * 50_000);
        assert!(plan(edge).is_ok());
        for further in [1, 6_250] {
            let hz = edge.strict_add_signed(sign * further);
            assert!(matches!(plan(hz), Err(WindowError::Unreachable(f)) if f == hz));
        }
    }
}

#[test]
fn preflight_and_receiver_both_exclude_guard_only_noise_strips() {
    let geometry = ReceiverGeometry {
        min_tuner_hz: 24_000_000,
        max_tuner_hz: 1_700_000_000,
        decimation: 1,
        ..RECEIVER
    };
    // Sixteen touching passbands fill the usable 200 kHz at 250 kS/s.
    let settings = RangeSettings::new(150_000_000, 150_187_500);
    let grid = settings.grid().expect("grid");
    let center = 150_093_750;
    let plan = RangePlan::new(grid, geometry, &BTreeSet::new(), center).expect("split");
    assert_eq!(plan.windows().len(), 2);
    for i in 0..2 {
        plan.receiver(i, ClusterConfig::default())
            .expect("usable references");
    }
    let full = ScanCluster {
        center_hz: center,
        center_range_hz: center..=center,
        channel_indices: (0..16).collect(),
    };
    let members = channels(settings, &grid.centers().collect::<Vec<_>>());
    let config = ClusterConfig::default();
    let rate = geometry.effective_rate();
    // Existing bookmark receivers retain their original reference policy.
    ClusterReceiver::new(&members, &full, center, rate, config).expect("unrestricted");
    let restricted = ClusterReceiver::with_reference_span(
        members.into(),
        &full,
        center,
        rate,
        config,
        Some(plan.usable_span_hz),
    );
    assert!(matches!(
        restricted,
        Err(ReceiveError::Detector(
            DetectorError::InsufficientReference { .. }
        ))
    ));
}
