use super::*;
use crate::{
    DEFAULT_DWELL_MS, DEFAULT_HANG_MS, DWELL_MAX_MS, DWELL_MIN_MS, HANG_MAX_MS, HANG_MIN_MS,
};

#[test]
fn inclusive_default_grid_has_801_centers_in_either_direction() {
    let mut settings = RangeSettings::new(150_000_000, 160_000_000);
    let grid = settings.grid().expect("valid defaults");
    assert_eq!(grid.count(), 801);
    assert_eq!(grid.settings(), settings);
    assert_eq!(grid.centers().next(), Some(150_000_000));
    assert_eq!(grid.centers().next_back(), Some(160_000_000));
    settings.direction = Direction::Down;
    let down = settings.grid().expect("reversed grid");
    assert!(grid.centers().eq(down.centers().rev()));
    assert!(grid.centers().all(|hz| down.contains_hz(hz)));
}

#[test]
fn typed_limits_anchor_down_at_the_last_whole_step() -> Result<(), RangeError> {
    let grid = RangeSettings {
        spacing_hz: parse_khz("12.5")?,
        bandwidth_hz: parse_khz("10.001")?,
        direction: Direction::Down,
        ..RangeSettings::new(parse_mhz("150.000")?, parse_mhz("150.031")?)
    }
    .grid()?;
    assert_eq!(grid.settings().bandwidth_hz, 10_001);
    assert!(grid.centers().eq([150_025_000, 150_012_500, 150_000_000]));
    for hz in [149_999_999, 150_000_001, 150_031_000, 150_037_500] {
        assert!(!grid.contains_hz(hz));
    }
    Ok(())
}

#[test]
fn decimal_input_handles_single_hz_and_integer_boundaries() {
    assert_eq!(parse_mhz(" 00150.000001 "), Ok(150_000_001));
    assert_eq!(parse_mhz("0"), Ok(0));
    assert_eq!(parse_khz("25"), Ok(25_000));
    assert_eq!(parse_khz("0.001"), Ok(1));
    assert_eq!(parse_khz("4294967.295"), Ok(u32::MAX));
    assert_eq!(parse_mhz("18446744073709.551615"), Ok(u64::MAX));
    for input in [
        "", " ", "+1", "-1", "1e3", "NaN", "inf", "1.", ".", "1.2.3", "1 0", "1,25", "3 MHz", "１",
    ] {
        assert_eq!(parse_mhz(input), Err(RangeError::InvalidMhz), "{input}");
        assert_eq!(parse_khz(input), Err(RangeError::InvalidKhz), "{input}");
    }
    for input in [
        "1.0000001",
        "18446744073709.551616",
        "18446744073710",
        "99999999999999999999",
    ] {
        assert_eq!(parse_mhz(input), Err(RangeError::InvalidMhz), "{input}");
    }
    for input in ["12.5001", "4294967.296"] {
        assert_eq!(parse_khz(input), Err(RangeError::InvalidKhz), "{input}");
    }
}

#[test]
fn reversed_limits_and_unsupported_filters_fail_before_iteration() {
    let mut s = RangeSettings::new(100_000, 200_000);
    assert_eq!(RangeSettings::new(1, 0).grid(), Err(RangeError::Reversed));
    s.spacing_hz = 0;
    assert_eq!(s.grid(), Err(RangeError::ZeroSpacing));
    s.spacing_hz = 12_499;
    assert_eq!(s.grid(), Err(RangeError::Overlap));
    for bandwidth_hz in [0, 999, 50_001, u32::MAX] {
        s.bandwidth_hz = bandwidth_hz;
        assert_eq!(s.grid(), Err(RangeError::Bandwidth));
    }
}

#[test]
fn timing_and_filter_bounds_are_inclusive_and_never_clamped() {
    let s = RangeSettings::new(100_000, 200_000);
    assert_eq!((s.dwell_ms, s.hang_ms), (DEFAULT_DWELL_MS, DEFAULT_HANG_MS));
    for dwell_ms in [DWELL_MIN_MS - 1, DWELL_MAX_MS + 1] {
        assert_eq!(
            RangeSettings { dwell_ms, ..s }.grid(),
            Err(RangeError::Dwell)
        );
    }
    for hang_ms in [HANG_MIN_MS - 1, HANG_MAX_MS + 1] {
        assert_eq!(RangeSettings { hang_ms, ..s }.grid(), Err(RangeError::Hang));
    }
    for (bandwidth_hz, dwell_ms, hang_ms) in [
        (1_000, DWELL_MIN_MS, HANG_MIN_MS),
        (50_000, DWELL_MAX_MS, HANG_MAX_MS),
    ] {
        let settings = RangeSettings {
            spacing_hz: 50_000,
            bandwidth_hz,
            dwell_ms,
            hang_ms,
            ..s
        };
        assert_eq!(settings.grid().map(FrequencyGrid::settings), Ok(settings));
    }
}

#[test]
fn maximum_count_is_lazy_and_an_extra_center_is_an_error() {
    let span = u64::from(u32::MAX - 1) * 12_500;
    let max = RangeSettings::new(u64::MAX - span, u64::MAX)
        .grid()
        .expect("largest grid");
    assert_eq!(max.count(), u32::MAX);
    assert_eq!(max.centers().next_back(), Some(u64::MAX));
    assert!(max.contains_hz(u64::MAX));
    for upper in [span + 12_500, u64::MAX] {
        assert_eq!(
            RangeSettings::new(0, upper).grid(),
            Err(RangeError::TooManyCenters)
        );
    }
}

#[test]
fn both_orders_match_independent_repeated_addition_near_both_integer_limits() {
    for spacing_hz in [1_000, 1_001, 6_250, 12_500, u32::MAX] {
        for span in [0, 1, 999, 1_000, 12_499, 12_500, 31_000, 100_000] {
            for low in [0, 89, u64::MAX - span] {
                let high = low + span;
                let mut expected = Vec::new();
                let mut hz = low;
                while hz <= high {
                    expected.push(hz);
                    let Some(next) = hz.checked_add(u64::from(spacing_hz)) else {
                        break;
                    };
                    hz = next;
                }
                for direction in [Direction::Up, Direction::Down] {
                    let s = RangeSettings {
                        direction,
                        spacing_hz,
                        bandwidth_hz: 1_000,
                        ..RangeSettings::new(low, high)
                    };
                    let grid = s.grid().expect("small grid");
                    assert_eq!(grid.centers().len(), expected.len());
                    assert!(grid.centers().eq(expected.iter().copied()));
                    assert!(expected.iter().all(|&f| grid.contains_hz(f)));
                    expected.reverse();
                }
            }
        }
    }
}
