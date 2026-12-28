use super::*;

#[test]
fn a_read_ends_at_the_first_required_hop_even_if_it_contains_another_dwell() {
    let mut s = RangeSweep::new(
        SESSION,
        grid(Direction::Up, B),
        [&[A][..], &[B]],
        &BTreeSet::new(),
    )
    .expect("plan");
    settle(&mut s);
    let v = s.status().visit;
    let mut emitted = 0;
    let after = s
        .push(v, &vec![Complex::default(); 50_000], |update, block| {
            assert_eq!(update.status.visit, v);
            assert_eq!(update.status.owner(), None);
            emitted = block.end_sample;
        })
        .expect("IQ");
    assert!((100 * MS..110 * MS).contains(&emitted));
    assert_eq!(after.visit.window, 1);
    assert_eq!(after.phase, Phase::Tuning);
}

#[test]
fn short_call_and_retained_opening_audio_are_independent_of_iq_chunks() {
    use std::f64::consts::TAU;
    let mut iq = vec![Complex::default(); 60_000];
    // 90 ms of quiet then a fresh 70 ms call in a singleton window.
    for (sample, n) in iq[18_000..32_000].iter_mut().zip(0_u32..) {
        let t = TAU * f64::from(n) / f64::from(RATE);
        let phase = 25_000.0 * t - 1.5 * (1_000.0 * t).cos();
        #[allow(clippy::cast_possible_truncation)]
        let fm = Complex::new(phase.cos() as f32, phase.sin() as f32);
        *sample = fm * 0.4;
    }
    let replay = |chunk: usize| {
        let mut s = single(A);
        let v = s.status().visit;
        let mut frames = Vec::new();
        for samples in iq.chunks(chunk) {
            s.push(v, samples, |update, block| {
                frames.push((
                    update,
                    block.end_sample,
                    block.audible,
                    block.audio.to_vec(),
                ));
            })
            .expect("settled IQ");
        }
        let target = s.status().owner().expect("short call");
        assert_eq!(target.frequency_hz, A);
        assert_eq!(
            frames.iter().find(|f| f.2 == Some(0)).expect("heard").1,
            target.first_end_sample
        );
        assert!(target.first_end_sample < 130 * MS);
        assert!(matches!(
            s.push(v, &[Complex::new(f32::NAN, 0.0)], |_, _| {}),
            Err(SweepError::Receive(_))
        ));
        assert!(s.push(v, &iq[..100], |_, _| {}).is_err());
        assert_eq!(s.command(STOP).expect("loss").retired, Some(target));
        frames
    };
    let contiguous = replay(iq.len());
    assert_eq!(contiguous, replay(137));
}
