//! Receiver preflight and settled synthetic IQ. No hardware or bookmarks.
use sdr_scanner::cluster::{ClusterConfig, ClusterSquelch, DetectorError};
use sdr_scanner::range::windows::{RangePlan, ReceiverGeometry, WindowError};
use sdr_scanner::range::{Direction, RangeSettings};
use sdr_types::Complex;
use std::collections::BTreeSet;

const CENTER: u64 = 150_000_000;
const BASE: ReceiverGeometry = ReceiverGeometry {
    source_id: 17,
    min_tuner_hz: 0,
    max_tuner_hz: u32::MAX,
    converter_offset_hz: 0.0,
    capture_rate_hz: 250_000,
    decimation: 1,
};

fn manual_config() -> ClusterConfig {
    ClusterConfig {
        squelch: ClusterSquelch::Manual(-40.0),
        ..ClusterConfig::default()
    }
}

fn plan(settings: RangeSettings, geometry: ReceiverGeometry) -> Result<RangePlan, WindowError> {
    RangePlan::new(
        settings.grid().expect("valid grid"),
        geometry,
        &BTreeSet::new(),
        CENTER,
    )
}

fn assert_coverage(
    plan: &RangePlan,
    settings: RangeSettings,
    geometry: ReceiverGeometry,
    locked: &BTreeSet<u64>,
) {
    let expected = settings
        .grid()
        .expect("valid grid")
        .centers()
        .filter(|hz| !locked.contains(hz));
    let mut seen = Vec::new();
    let rate = geometry.capture_rate_hz;
    let guarded = rate - 2 * rate.div_ceil(10);
    for (index, window) in plan.windows().iter().enumerate() {
        assert_ne!(window.channels_hz(), []);
        assert!((24_000_000..=1_700_000_000).contains(&window.tuner_hz));
        assert!((geometry.min_tuner_hz..=geometry.max_tuner_hz).contains(&window.tuner_hz));
        for &hz in window.channels_hz() {
            let occupied = 2 * hz.abs_diff(window.center_hz) + u64::from(settings.bandwidth_hz);
            assert!(occupied <= u64::from(guarded));
            if geometry.decimation > 1 {
                assert!(occupied * 10 * u64::from(geometry.decimation) <= 9 * u64::from(rate));
            }
            seen.push(hz);
        }
        plan.receiver(index, manual_config())
            .expect("detector has references and NFM path builds");
    }
    assert_eq!(seen.len(), plan.eligible_count());
    assert!(seen.into_iter().eq(expected));
}

#[test]
fn every_airspy_and_rtl_profile_builds_all_visits() {
    let settings = RangeSettings::new(CENTER, CENTER + 10_000_000);
    for rate in [
        2_500_000_u32,
        10_000_000,
        250_000,
        1_024_000,
        1_536_000,
        1_792_000,
        1_920_000,
        2_048_000,
        2_160_000,
        2_400_000,
        2_560_000,
        2_880_000,
        3_200_000,
    ] {
        // Both a wide capture and the automatic NFM frontend setting.
        for decimation in [1, 1 << (rate / 50_000).ilog2()] {
            let geometry = ReceiverGeometry {
                capture_rate_hz: rate,
                decimation,
                ..BASE
            };
            let up = plan(settings, geometry).expect("supported profile");
            assert_eq!(up.eligible_count(), 801);
            assert_coverage(&up, settings, geometry, &BTreeSet::new());
            if rate == 2_500_000 && decimation == 1 {
                assert_eq!(up.windows().len(), 6);
            }
        }
    }
}

#[test]
fn locked_endpoints_and_interior_holes_reverse_without_moving_seams() {
    let locked = BTreeSet::from([
        CENTER,
        CENTER + 12_500,
        CENTER + 62_500,
        CENTER + 187_500,
        CENTER + 400_000,
    ]);
    let settings = RangeSettings::new(CENTER, CENTER + 400_001);
    let reverse = RangeSettings {
        direction: Direction::Down,
        ..settings
    };
    let visit = |s: RangeSettings| {
        RangePlan::new(s.grid().expect("grid"), BASE, &locked, CENTER).expect("plan with holes")
    };
    let up = visit(settings);
    let down = visit(reverse);
    assert_coverage(&up, settings, BASE, &locked);
    assert_coverage(&down, reverse, BASE, &locked);
    assert_eq!(up.windows().len(), down.windows().len());
    for (a, b) in up.windows().iter().zip(down.windows().iter().rev()) {
        assert_eq!(a.center_hz, b.center_hz);
        assert!(a.channels_hz().iter().eq(b.channels_hz().iter().rev()));
    }
}

// Independently enumerate every allowed tuner center. The filter and
// detector have ample unused spectrum in this sparse four-point fixture.
#[test]
fn every_subset_matches_small_exhaustive_tuner_oracle() {
    const TUNER: u32 = 150_000_000;
    let geometry = ReceiverGeometry {
        min_tuner_hz: TUNER - 3,
        max_tuner_hz: TUNER + 3,
        ..BASE
    };
    for spacing in 62_499..=62_502 {
        let settings = RangeSettings {
            spacing_hz: spacing,
            ..RangeSettings::new(CENTER - 93_750, CENTER + 93_756)
        };
        let grid = settings.grid().expect("grid");
        assert_eq!(grid.count(), 4);
        for mask in 0u8..16 {
            let locked = grid
                .centers()
                .enumerate()
                .filter_map(|(i, hz)| (mask & (1 << i) != 0).then_some(hz))
                .collect::<BTreeSet<_>>();
            let actual = RangePlan::new(grid, geometry, &locked, CENTER);
            let points: Vec<_> = grid.centers().filter(|hz| !locked.contains(hz)).collect();
            let tuners = geometry.min_tuner_hz..=geometry.max_tuner_hz;
            let covers = |tune: u32, hz: u64| 2 * hz.abs_diff(u64::from(tune)) + 12_500 <= 200_000;
            let first_unreachable = points
                .iter()
                .find(|&&hz| !tuners.clone().any(|t| covers(t, hz)));
            if let Some(&hz) = first_unreachable {
                assert!(matches!(actual, Err(WindowError::Unreachable(f)) if f == hz));
            } else if points.is_empty() {
                let empty = actual.expect("empty plan");
                assert_eq!(empty.eligible_count(), 0);
                assert_eq!(empty.windows(), []);
            } else {
                let single = tuners
                    .clone()
                    .any(|t| points.iter().all(|&hz| covers(t, hz)));
                let result = actual.expect("reachable");
                assert_eq!(result.windows().len(), if single { 1 } else { 2 });
                assert_coverage(&result, settings, geometry, &locked);
            }
        }
    }
}

#[test]
fn exact_fit_and_one_hz_too_wide_at_guard_and_fractional_vfo_limits() {
    // Effective rate is 40,000 + 31/64 Hz, usable width 36,000 Hz.
    let fractional = ReceiverGeometry {
        capture_rate_hz: 2_560_031,
        decimation: 64,
        ..BASE
    };
    for (geometry, exact) in [(BASE, 187_500), (fractional, 23_500)] {
        for spacing_hz in [exact, exact + 1] {
            let settings = RangeSettings {
                spacing_hz,
                ..RangeSettings::new(CENTER, CENTER + u64::from(spacing_hz))
            };
            let p = plan(settings, geometry).expect("supported width");
            assert_eq!(p.windows().len(), if spacing_hz == exact { 1 } else { 2 });
            assert_coverage(&p, settings, geometry, &BTreeSet::new());
        }
    }
}

#[test]
fn a_singleton_can_need_an_interior_tune_to_expose_a_complete_noise_strip() {
    // At 22,230 Hz effective rate, the preferred tune, midpoint and
    // endpoints are all short a reference. Only five centers work.
    let geometry = ReceiverGeometry {
        capture_rate_hz: 355_680,
        decimation: 16,
        min_tuner_hz: 149_999_800,
        max_tuner_hz: 150_000_200,
        ..BASE
    };
    let settings = RangeSettings::new(CENTER, CENTER);
    let p = plan(settings, geometry).expect("interior tuner interval");
    assert!((CENTER + 85..=CENTER + 89).contains(&p.windows()[0].center_hz));
    assert_coverage(&p, settings, geometry, &BTreeSet::new());
}

#[test]
fn unsupported_resampler_ratio_fails_before_the_first_tune() {
    // At 39,062.5 samples/s the current 50 kHz IF resampler exceeds
    // its tap budget even though an individual NFM filter fits.
    let geometry = ReceiverGeometry {
        capture_rate_hz: 2_500_000,
        decimation: 64,
        ..BASE
    };
    let result = plan(RangeSettings::new(CENTER, CENTER + 100_000), geometry);
    assert!(matches!(
        result,
        Err(WindowError::Receiver { hz: CENTER, .. })
    ));
}

#[test]
fn decimated_dense_grid_reserves_noise_references_before_tuning() {
    // Ten touching filters would occupy the entire post-decimation spectrum.
    let settings = RangeSettings::new(CENTER, CENTER + 112_500);
    let geometry = ReceiverGeometry {
        decimation: 2,
        ..BASE
    };
    let p = plan(settings, geometry).expect("spare strips after splitting");
    assert_eq!(p.windows().len(), 2);
    assert_coverage(&p, settings, geometry, &BTreeSet::new());

    let narrow = ReceiverGeometry {
        decimation: 16,
        ..BASE
    };
    assert!(matches!(
        plan(settings, narrow),
        Err(WindowError::Detector {
            hz: CENTER,
            source: DetectorError::InsufficientReference { .. }
        })
    ));
}

#[test]
fn converter_is_applied_once_and_unreachable_final_channel_fails_entire_plan() {
    const TUNE: u32 = 128_080_000;
    for (center, offset) in [(8_080_000, 120_000_000.0), (248_080_000, -120_000_000.0)] {
        let geometry = ReceiverGeometry {
            min_tuner_hz: TUNE,
            max_tuner_hz: TUNE,
            converter_offset_hz: offset,
            ..BASE
        };
        let mut settings = RangeSettings::new(center - 93_750, center + 93_750);
        let p = plan(settings, geometry).expect("converter");
        assert_coverage(&p, settings, geometry, &BTreeSet::new());
        assert_eq!(p.windows()[0].center_hz, center);
        assert_eq!(p.windows()[0].tuner_hz, TUNE);
        settings.upper_hz += 12_500;
        assert!(
            matches!(plan(settings, geometry), Err(WindowError::Unreachable(hz)) if hz == settings.upper_hz)
        );
    }
    for outside in [8_080_000, 1_800_000_000] {
        assert!(
            matches!(plan(RangeSettings::new(outside, outside), BASE), Err(WindowError::Unreachable(hz)) if hz == outside)
        );
    }
}

#[test]
fn malformed_geometry_fails_before_any_visit() {
    let settings = RangeSettings::new(CENTER, CENTER);
    for geometry in [
        ReceiverGeometry {
            capture_rate_hz: 0,
            ..BASE
        },
        ReceiverGeometry {
            decimation: 0,
            ..BASE
        },
        ReceiverGeometry {
            decimation: 3,
            ..BASE
        },
        ReceiverGeometry {
            decimation: 1 << 31,
            ..BASE
        },
        ReceiverGeometry {
            min_tuner_hz: 60_000_000,
            max_tuner_hz: 59_999_999,
            ..BASE
        },
    ] {
        assert!(matches!(
            plan(settings, geometry),
            Err(WindowError::InvalidGeometry)
        ));
    }
}

#[test]
fn invalid_converter_offsets_are_rejected_before_casting() {
    let settings = RangeSettings::new(CENTER, CENTER);
    for converter_offset_hz in [f64::MAX, f64::MIN, f64::NAN, 0.25, -4_000_000_000.0] {
        let geometry = ReceiverGeometry {
            converter_offset_hz,
            ..BASE
        };
        assert!(matches!(
            plan(settings, geometry),
            Err(WindowError::InvalidGeometry)
        ));
    }
}

#[test]
fn only_grid_members_and_planned_windows_are_valid() {
    let settings = RangeSettings::new(CENTER, CENTER + 12_500);
    let grid = settings.grid().expect("grid");
    let one = plan(settings, BASE).expect("one window");
    assert!(matches!(
        one.receiver(1, manual_config()),
        Err(WindowError::UnknownWindow(1))
    ));
    let p = RangePlan::new(grid, BASE, &BTreeSet::from([CENTER + 1]), CENTER);
    assert!(matches!(p, Err(WindowError::InvalidLockout(hz)) if hz == CENTER + 1));
}

#[test]
fn source_grid_and_exclusion_edits_retire_a_snapshot() {
    let settings = RangeSettings::new(CENTER, CENTER + 12_500);
    let grid = settings.grid().expect("grid");
    let p = plan(settings, BASE).expect("plan");
    let locked = BTreeSet::new();
    p.validate(grid, BASE, &locked).expect("unchanged");
    for change in [
        ReceiverGeometry {
            source_id: 18,
            ..BASE
        },
        ReceiverGeometry {
            capture_rate_hz: 2_500_000,
            ..BASE
        },
        ReceiverGeometry {
            decimation: 2,
            ..BASE
        },
        ReceiverGeometry {
            converter_offset_hz: 1.0,
            ..BASE
        },
        ReceiverGeometry {
            min_tuner_hz: 24_000_000,
            ..BASE
        },
    ] {
        assert!(matches!(
            p.validate(grid, change, &locked),
            Err(WindowError::Stale)
        ));
    }
    let changed = RangeSettings::new(CENTER, CENTER)
        .grid()
        .expect("changed grid");
    assert!(matches!(
        p.validate(changed, BASE, &locked),
        Err(WindowError::Stale)
    ));
    assert!(matches!(
        p.validate(grid, BASE, &BTreeSet::from([CENTER])),
        Err(WindowError::Stale)
    ));
}

#[test]
fn current_tune_is_reused_only_with_adequate_dc_clearance() {
    let settings = RangeSettings::new(CENTER + 50_000, CENTER + 75_000);
    assert_eq!(
        plan(settings, BASE).expect("fits").windows()[0].center_hz,
        CENTER
    );
    let settings = RangeSettings::new(CENTER, CENTER);
    let a = plan(settings, BASE).expect("singleton");
    let b = plan(settings, BASE).expect("repeat");
    assert_eq!(a.windows(), b.windows());
    assert_eq!(a.windows()[0].center_hz, CENTER - 6_250);
}

#[test]
#[allow(clippy::cast_possible_truncation, reason = "unit IQ")]
fn adjacent_dense_channels_and_an_unavoidable_dc_call_reach_the_correct_path() {
    let fixed = ReceiverGeometry {
        min_tuner_hz: 150_000_000,
        max_tuner_hz: 150_000_000,
        ..BASE
    };
    let converter = ReceiverGeometry {
        converter_offset_hz: 120_000_000.0,
        ..BASE
    };
    let dense = RangeSettings::new(CENTER - 6_250, CENTER + 6_250);
    let reverse = RangeSettings {
        direction: Direction::Down,
        ..dense
    };
    for (settings, geometry) in [
        (RangeSettings::new(CENTER, CENTER), fixed),
        (dense, BASE),
        (reverse, converter),
    ] {
        let p = plan(settings, geometry).expect("plan");
        assert_eq!(p.windows()[0].center_hz, CENTER);
        for (slot, hz) in settings.grid().expect("grid").centers().enumerate() {
            let mut rx = p.receiver(0, manual_config()).expect("configured path");
            let offset = i32::try_from(i128::from(hz) - i128::from(CENTER)).expect("offset");
            let iq: Vec<_> = (0..BASE.capture_rate_hz / 4)
                .map(|n| {
                    let t = std::f64::consts::TAU * f64::from(n) / f64::from(BASE.capture_rate_hz);
                    let phase = f64::from(offset) * t - 1.5 * (1_000.0 * t).cos();
                    let (q, i) = phase.sin_cos();
                    Complex::new(i as f32, q as f32) * 0.4
                })
                .collect();
            let mut heard = false;
            for chunk in iq.chunks(997) {
                rx.push(chunk, |block| {
                    if let Some(owner) = block.audible {
                        assert_eq!(owner, slot);
                        heard |= block.audio.iter().any(|s| s.l.abs() > 0.001);
                    }
                })
                .expect("settled IQ");
            }
            assert!(heard, "missing {hz} Hz");
        }
    }
}

#[test]
fn narrow_channels_with_an_isolated_interior_call_keep_exact_coverage() {
    let geometry = ReceiverGeometry {
        capture_rate_hz: 2_500_000,
        ..BASE
    };
    let settings = RangeSettings {
        spacing_hz: 1_300,
        bandwidth_hz: 1_000,
        ..RangeSettings::new(CENTER, CENTER + 1_950_000)
    };
    let locked = BTreeSet::from([CENTER + 749 * 1_300, CENTER + 751 * 1_300]);
    let grid = settings.grid().expect("grid");
    let p = RangePlan::new(grid, geometry, &locked, CENTER).expect("plan");
    assert_coverage(&p, settings, geometry, &locked);
}

#[test]
fn unsupported_detector_rate_reports_the_first_eligible_frequency() {
    let geometry = ReceiverGeometry {
        capture_rate_hz: 40_000_000,
        ..BASE
    };
    let grid = RangeSettings::new(CENTER, CENTER + 50_000)
        .grid()
        .expect("valid");
    let locked = BTreeSet::from([CENTER]);
    // The bands fit geometrically, but the FFT size exceeds its budget.
    // Shrinking the window cannot fix this error.
    let result = RangePlan::new(grid, geometry, &locked, CENTER);
    assert!(matches!(result,
        Err(WindowError::Detector {hz, source: DetectorError::UnsupportedRate})
        if hz == CENTER + 12_500
    ));
}
