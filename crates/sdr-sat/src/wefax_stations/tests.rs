use super::*;

#[test]
fn great_circle_new_orleans_to_boston_is_about_2200km() {
    // NMG ~ (30.0, -90.0), Boston ~ (42.4, -71.0). Verified by hand via
    // both haversine and the spherical law of cosines: true great-circle
    // distance between these rounded coordinates is ~2,184 km (the
    // brief's original ~1,900 km / 1,800..2,100 estimate was incorrect).
    let d = great_circle_km(30.0, -90.0, 42.4, -71.0);
    assert!((2_100.0..2_300.0).contains(&d), "got {d} km");
}

#[test]
fn stations_ranked_nearest_first_from_new_orleans() {
    // From NMG's location, NMG is nearest.
    let ranked = stations_by_distance(30.0, -90.0);
    assert!(!ranked.is_empty());
    assert_eq!(ranked[0].0.name, "NMG New Orleans");
    // strictly non-decreasing distance
    assert!(ranked.windows(2).all(|w| w[0].1 <= w[1].1));
}

#[test]
fn catalog_channels_are_plausible_hf() {
    for s in KNOWN_WEFAX_STATIONS {
        assert!(!s.channels.is_empty(), "{} has no channels", s.name);
        for channel in s.channels {
            let f = channel.freq_hz;
            assert!((2_000_000..25_000_000).contains(&f), "{}: {f} Hz", s.name);
        }
    }
}

#[test]
fn every_scheduled_product_is_unique_and_reachable_on_its_channel() {
    use std::collections::HashSet;
    let mut channels = HashSet::new();
    let mut slots = HashSet::new();
    let midnight = utc("00:00:00");
    for s in KNOWN_WEFAX_STATIONS {
        for c in s.channels {
            assert!(channels.insert(c.freq_hz));
            assert!(!c.windows.is_empty());
            let mut times = HashSet::new();
            for w in c.windows {
                assert!(!w.products.is_empty());
                assert!(w.start_min_utc < 1440 && w.end_min_utc < 1440);
                for p in w.products {
                    let m = p.start_min_utc;
                    assert!(times.insert(m), "duplicate at {m} on {}", c.freq_hz);
                    slots.insert((s.name, m));
                    assert!(is_active_at_minute(c, m));
                    assert_ne!(p.name, "");
                    let at = midnight
                        .checked_add(SignedDuration::from_mins(i64::from(m)))
                        .unwrap();
                    assert_eq!(next_product(c, at), Some((at, p.name)));
                }
            }
        }
    }
    assert_eq!(channels.len(), 17);
    assert_eq!(slots.len(), 271);
}

#[test]
fn channel_windows_do_not_overlap_and_products_follow_transmission_order() {
    for (_, c, _) in channels_by_distance(0.0, 0.0) {
        let mut occupied = [false; 1440];
        for w in c.windows {
            // Measure from this block's start so 00:08 follows 23:58.
            let elapsed = |m: u16| (m + 1440 - w.start_min_utc) % 1440;
            let duration = elapsed(w.end_min_utc);
            assert!(duration > 0);
            for offset in 0..duration {
                let minute = (w.start_min_utc + offset) % 1440;
                let active = &mut occupied[usize::from(minute)];
                assert!(!*active, "overlapping blocks on {} Hz", c.freq_hz);
                *active = true;
            }
            let mut previous = None;
            for product in w.products {
                let offset = elapsed(product.start_min_utc);
                assert!(offset < duration);
                assert!(
                    previous.is_none_or(|last| last < offset),
                    "out of order at {product:?}"
                );
                previous = Some(offset);
            }
        }
        for minute in 0..1440 {
            assert_eq!(
                is_active_at_minute(c, minute),
                occupied[usize::from(minute)]
            );
        }
    }
}

#[test]
fn representative_starts_on_all_seventeen_assigned_frequencies() {
    // Expected session counts and first transmissions after midnight.
    for (hz, blocks, first) in [
        (4_317_900, 4, "00:00:00"),
        (8_503_900, 4, "00:00:00"),
        (12_789_900, 4, "00:00:00"),
        (17_146_400, 2, "12:00:00"),
        (4_235_000, 2, "02:30:00"),
        (6_340_500, 4, "02:30:00"),
        (9_110_000, 4, "02:30:00"),
        (12_750_000, 2, "14:00:00"),
        (4_346_000, 4, "01:40:00"),
        (8_682_000, 6, "01:40:00"),
        (12_786_000, 6, "01:40:00"),
        (17_151_200, 6, "01:40:00"),
        (22_527_000, 2, "18:42:00"),
        (2_054_000, 4, "00:08:00"),
        (4_298_000, 4, "00:08:00"),
        (8_459_000, 4, "00:08:00"),
        (12_412_500, 4, "00:08:00"),
    ] {
        let c = channel(hz);
        assert_eq!(c.windows.len(), blocks, "{hz} Hz");
        assert_eq!(
            next_product(c, utc("00:00:00")).unwrap().0,
            utc(first),
            "{hz} Hz"
        );
    }
}

#[test]
fn no_schedule_has_no_activity_or_upcoming_events() {
    let c = WefaxChannel {
        freq_hz: 4_235_000,
        windows: &[],
    };
    let now = utc("03:15:00");
    assert!(!is_active(&c, now));
    assert!(next_window_start(&c, now).is_none());
    assert!(next_product(&c, now).is_none());
}

#[test]
fn band_hint_boundaries() {
    assert_eq!(band_hint(5_900_000), "night");
    assert_eq!(band_hint(6_000_000), "transitional");
    assert_eq!(band_hint(9_900_000), "transitional");
    assert_eq!(band_hint(10_000_000), "day");
    // Exact edges: each named threshold is the first Hz of its band.
    assert_eq!(band_hint(TRANSITIONAL_BAND_MIN_HZ - 1), "night");
    assert_eq!(band_hint(TRANSITIONAL_BAND_MIN_HZ), "transitional");
    assert_eq!(band_hint(DAY_BAND_MIN_HZ - 1), "transitional");
    assert_eq!(band_hint(DAY_BAND_MIN_HZ), "day");
}

#[test]
fn channels_by_distance_is_nonempty_and_station_ordered() {
    let rows = channels_by_distance(30.0, -90.0);
    let total_channels: usize = KNOWN_WEFAX_STATIONS.iter().map(|s| s.channels.len()).sum();
    assert_eq!(rows.len(), total_channels);
    assert!(!rows.is_empty());
    // First row must belong to the nearest station (NMG from New
    // Orleans), matching `stations_by_distance`'s own ranking test.
    assert_eq!(rows[0].0, "NMG New Orleans");

    // Station distance is non-decreasing as rows progress (channels
    // within a station share its distance, so this holds across the
    // whole flattened list, not just at station boundaries).
    assert!(rows.windows(2).all(|w| w[0].2 <= w[1].2));
}

#[test]
fn format_channel_khz_trims_trailing_zero() {
    assert_eq!(format_channel_khz(4_235_000), "4235 kHz");
    assert_eq!(format_channel_khz(6_340_500), "6340.5 kHz");
}

fn channel(hz: u64) -> &'static WefaxChannel {
    KNOWN_WEFAX_STATIONS
        .iter()
        .flat_map(|s| s.channels)
        .find(|c| c.freq_hz == hz)
        .unwrap()
}

fn utc(time: &str) -> Timestamp {
    format!("2026-12-31T{time}Z").parse().unwrap()
}

#[test]
fn boston_uses_distinct_day_and_night_channels_and_breaks_between_blocks() {
    let night = channel(4_235_000);
    let both = channel(6_340_500);
    let day = channel(12_750_000);
    for (time, expected) in [
        ("02:29:59", [false, false, false]),
        ("02:30:00", [true, true, false]),
        ("06:30:00", [false, false, false]),
        ("10:39:00", [true, true, false]),
        ("11:20:00", [false, false, false]),
        ("14:00:00", [false, true, true]),
        ("22:39:00", [false, true, true]),
    ] {
        assert_eq!(
            [night, both, day].map(|c| is_active(c, utc(time))),
            expected,
            "{time}"
        );
    }
    assert_eq!(
        next_product(night, utc("03:25:01")),
        Some((utc("03:38:00"), "Surface analysis · NW Atlantic (part 2)"))
    );
    assert_eq!(
        next_product(day, utc("03:25:01")),
        Some((utc("14:00:00"), "Test pattern"))
    );
}

#[test]
fn starts_are_inclusive_to_the_instant_and_roll_over_safely() {
    let c = channel(4_235_000);
    let start = utc("02:30:00");
    assert_eq!(next_window_start(c, start), Some(start));
    assert_eq!(next_product(c, start), Some((start, "Test pattern")));
    let past = utc("02:30:00.001");
    assert_eq!(next_window_start(c, past), Some(utc("07:45:00")));
    assert_eq!(next_product(c, past).unwrap().0, utc("02:33:00"));
    let tomorrow = "2027-01-01T02:30:00Z".parse().unwrap();
    assert_eq!(next_window_start(c, utc("11:00:00")), Some(tomorrow));
    assert_eq!(next_product(c, utc("11:00:00")).unwrap().0, tomorrow);
    assert!(next_product(c, Timestamp::MAX).is_none());
    assert!(next_window_start(c, Timestamp::MAX).is_none());
    assert!(!is_active_at_minute(c, 1440));
}

#[test]
fn newly_listed_frequencies_follow_their_own_transmit_times() {
    let gulf = channel(17_146_400);
    assert!(!is_active(gulf, utc("06:05:00")));
    assert_eq!(
        next_product(gulf, utc("06:05:00")).unwrap().0,
        utc("12:00:00")
    );
    assert!(is_active(gulf, utc("20:45:00")));
    let pacific = channel(22_527_000);
    assert!(!is_active(pacific, utc("18:32:00")));
    assert_eq!(
        next_window_start(pacific, utc("18:00:00")),
        Some(utc("18:40:00"))
    );
    assert_eq!(
        next_product(pacific, utc("18:00:00")).unwrap().0,
        utc("18:42:00")
    );
    assert!(is_active(pacific, utc("00:01:00")));
    assert!(!is_active(pacific, utc("00:06:00")));
    assert!(!is_active(channel(4_346_000), utc("19:00:00")));
    let kodiak = channel(2_054_000);
    assert!(is_active(kodiak, utc("00:05:00")));
    assert_eq!(
        next_product(kodiak, utc("23:59:00")).unwrap().0,
        "2027-01-01T00:08:00Z".parse::<Timestamp>().unwrap()
    );
    assert_eq!(
        next_product(kodiak, utc("00:10:00")).unwrap().0,
        utc("00:18:00")
    );
    assert!(!is_active(kodiak, utc("01:00:00")));
}
