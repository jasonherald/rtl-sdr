use super::*;

const LENGTH: usize = CTCSS_MIN_HITS * CTCSS_WINDOW_SAMPLES;

fn signal(tones: &[(f32, f32)], n: usize) -> Vec<f32> {
    (0_u32..)
        .take(n)
        .map(|i| {
            #[allow(clippy::cast_precision_loss, reason = "short synthetic recordings")]
            let t = std::f32::consts::TAU * i as f32 / CTCSS_SAMPLE_RATE_HZ;
            tones
                .iter()
                .map(|&(hz, amplitude)| (hz * t).sin() * amplitude)
                .sum()
        })
        .collect()
}

#[test]
fn all_table_tones_need_three_complete_matching_windows() {
    let mut id = CtcssIdentifier::default();
    for &hz in CTCSS_TONES_HZ {
        id.reset();
        let audio = signal(&[(hz, 0.12), (910.0, 0.5)], LENGTH);
        for chunk in audio[..LENGTH - 1].chunks(473) {
            assert_eq!(id.observe(chunk), CtcssReading::Unknown, "{hz}");
        }
        assert_eq!(
            id.observe(&audio[LENGTH - 1..]),
            CtcssReading::Tone(CtcssTone::from_hz(hz).expect("supported")),
            "{hz}"
        );
    }
}

#[test]
fn weak_silent_ambiguous_and_speech_like_signals_stay_unknown() {
    for mix in [
        &[][..],
        &[(100.0, 0.0001)],
        &[(120.0, 0.2)],
        &[(60.0, 0.2)],
        &[(100.0, 0.01), (910.0, 0.5)],
        &[(100.0, 0.2), (123.0, 0.18)],
        &[(150.0, 0.2), (151.4, 0.2)],
        &[(300.0, 0.2), (910.0, 0.3)],
    ] {
        let mut id = CtcssIdentifier::default();
        assert_eq!(
            id.observe(&signal(mix, LENGTH * 3)),
            CtcssReading::Unknown,
            "{mix:?}"
        );
    }
    let mut id = CtcssIdentifier::default();
    for pitch in [100.0, 103.5, 100.0, 123.0, 151.4, 150.0] {
        let speech = signal(
            &[(pitch, 0.2), (450.0, 0.35), (1100.0, 0.25)],
            CTCSS_WINDOW_SAMPLES,
        );
        assert_eq!(id.observe(&speech), CtcssReading::Unknown);
    }
}

#[test]
fn discontinuities_and_other_tones_break_partial_evidence() {
    let first = signal(&[(100.0, 0.2)], LENGTH);
    let next = signal(&[(123.0, 0.2)], LENGTH);
    let mut id = CtcssIdentifier::default();
    for gap in [None, Some(f32::NAN), Some(f32::INFINITY)] {
        assert_eq!(id.observe(&first[..LENGTH - 1]), CtcssReading::Unknown);
        if let Some(sample) = gap {
            id.observe(&[sample]);
        } else {
            id.reset();
        }
        assert_eq!(id.observe(&first[LENGTH - 1..]), CtcssReading::Unknown);
        id.reset();
    }
    let stream = [first, next].concat();
    assert_eq!(id.observe(&stream), CtcssReading::Mixed);
    assert_eq!(
        CtcssReading::Mixed.combine(CtcssReading::Unknown),
        CtcssReading::Mixed
    );
    assert_eq!(CtcssTone::from_hz(123.45), None);
}
