use super::*;

#[test]
fn verified_seventy_ms_opening_preserves_original_clock_gain_and_transcript() {
    for volume in [0.0_f32, 0.5] {
        let mut rig = Rig::new(None);
        rig.command(UiToDsp::SetVolume(volume));
        let (tx, rx) = mpsc::sync_channel(64);
        rig.command(UiToDsp::EnableTranscription(tx));
        let events = start(&mut rig, pair());
        read(&mut rig, 10, Input::Quiet);
        read(&mut rig, 5, Input::Upper);
        assert!(hits(&events).is_empty());
        assert!(rx.try_recv().is_err());
        rig.read(Input::Upper);
        let call = hits(&events).pop().unwrap();
        assert_eq!(call.mode, DemodMode::Nfm);
        assert_eq!(call.bandwidth_hz, 12_500);
        assert_eq!(call.start_sample, 1024 + 8 * READ_LEN as u64);
        assert_eq!(
            call.target.first_end_sample,
            call.start_sample + READ_LEN as u64
        );
        assert_eq!(call.target.frequency_hz, UPPER);
        let speaker = rig.state.bufs.audio.clone();
        rig.read(Input::Upper);
        stop(&mut rig, 1);
        assert!(
            matches!(rx.try_recv(), Ok(ChannelChanged(Some(marker))) if std::sync::Arc::ptr_eq(&marker, &call.transcript))
        );
        assert!(matches!(rx.try_recv(), Ok(SquelchOpened)));
        assert_eq!(speaker.len(), 4 * AUDIO_READ_FRAMES);
        for chunk in speaker.chunks(AUDIO_READ_FRAMES) {
            let Samples(pcm) = rx.try_recv().unwrap() else {
                unreachable!("missing opening")
            };
            assert!(pcm.iter().any(|s| s.abs() > PCM_FLOOR));
            for (frame, raw) in chunk.iter().zip(pcm.as_chunks::<2>().0) {
                assert_eq!(frame.l.to_bits(), (raw[0] * volume * volume).to_bits());
                assert_eq!(frame.r.to_bits(), (raw[1] * volume * volume).to_bits());
            }
        }
        assert!(matches!(rx.try_recv(), Ok(Samples(_))));
        assert!(matches!(rx.try_recv(), Ok(ChannelChanged(None))));
    }
}

#[test]
fn blips_and_cancelled_verification_never_emit_calls_or_speech() {
    for gap in [None, Some(Input::Gap), Some(Input::Disconnected)] {
        let mut rig = Rig::new(None);
        let (tx, rx) = mpsc::sync_channel(64);
        rig.command(UiToDsp::EnableTranscription(tx));
        let events = start(&mut rig, pair());
        read(&mut rig, 10, Input::Quiet);
        read(&mut rig, 3, Input::Upper);
        read(&mut rig, 30, Input::Quiet);
        read(&mut rig, 5, Input::Lower);
        if let Some(input) = gap {
            rig.read(input);
        } else {
            stop(&mut rig, 1);
        }
        assert!(rx.try_recv().is_err());
        assert_eq!(rig.state.bufs.audio.len(), 0);
        let events: Vec<_> = events.try_iter().map(|e| e.kind).collect();
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Event::HitStarted(_) | Event::HitEnded { .. }))
        );
        assert_eq!(
            matches!(events.last(), Some(Event::Failed(_))),
            gap.is_some()
        );
    }
}

// Different voice frequencies on opposite sides of the same capture.
#[allow(clippy::cast_possible_truncation)]
fn simultaneous() -> Vec<Complex> {
    upper_iq()
        .into_iter()
        .zip(0..RATE / 100)
        .map(|(upper, n)| {
            let t = TAU * f64::from(n) / f64::from(RATE);
            let tone = 2_000.0;
            let phase = -f64::from(OFFSET) * t - DEVIATION_HZ / tone * (tone * t).cos();
            let (q, i) = phase.sin_cos();
            upper + Complex::new(i as f32, q as f32) * AMPLITUDE
        })
        .collect()
}

fn feed(rig: &mut Rig, iq: &[Complex]) {
    let mut rest = iq;
    for n in [17, 1003, 5001, 127, 3111].into_iter().cycle() {
        if rest.is_empty() {
            break;
        }
        let (chunk, tail) = rest.split_at(n.min(rest.len()));
        rig.state.bufs.processed[..chunk.len()].copy_from_slice(chunk);
        crate::controller::cluster::process(&mut rig.state, &rig.tx, chunk.len());
        rest = tail;
    }
}

fn tone(samples: &[f32], hz: f64) -> f64 {
    let (sin, cos) = samples
        .iter()
        .step_by(2)
        .zip(0u32..)
        .fold((0.0, 0.0), |(s, c), (x, n)| {
            let (a, b) = (TAU * hz * f64::from(n) / 48_000.0).sin_cos();
            (s + a * f64::from(*x), c + b * f64::from(*x))
        });
    sin.hypot(cos)
}

#[test]
fn opposite_offsets_follow_direction_and_skip_with_late_asr() {
    for direction in [Direction::Up, Direction::Down] {
        let mut rig = Rig::new(None);
        let (tx, rx) = mpsc::sync_channel(256);
        rig.command(UiToDsp::EnableTranscription(tx));
        let events = start(
            &mut rig,
            RangeSettings {
                direction,
                ..pair()
            },
        );
        let iq = simultaneous().repeat(40);
        feed(&mut rig, &iq);
        let first = hits(&events).pop().unwrap();
        rig.command(UiToDsp::RangeSearch(Command::Skip(first.target)));
        feed(&mut rig, &iq);
        let second = hits(&events).pop().unwrap();
        let order = if direction == Direction::Up {
            [LOWER, UPPER]
        } else {
            [UPPER, LOWER]
        };
        assert_eq!(
            [first.target.frequency_hz, second.target.frequency_hz],
            order
        );
        stop(&mut rig, 1);
        for hit in [first, second] {
            check_tone(&rx, &hit);
        }
        assert_eq!(rig.tunes.try_iter().count(), 1);
    }
}

fn check_tone(rx: &mpsc::Receiver<sdr_transcription::TranscriptionInput>, hit: &RangeHit) {
    let ChannelChanged(Some(marker)) = rx.try_recv().unwrap() else {
        unreachable!("missing owner")
    };
    assert!(std::sync::Arc::ptr_eq(&marker, &hit.transcript));
    assert_eq!(marker.frequency_hz, hit.target.frequency_hz);
    let mut pcm = vec![];
    for packet in rx.try_iter() {
        match packet {
            Samples(chunk) => pcm.extend(chunk),
            ChannelChanged(None) => break,
            SquelchOpened => (),
            _ => unreachable!("unexpected speech handoff"),
        }
    }
    let expected = if marker.frequency_hz == LOWER {
        2000.0
    } else {
        1000.0
    };
    assert!(tone(&pcm, expected) > 5.0 * tone(&pcm, 3000.0 - expected));
}

#[test]
fn asr_overrun_inserts_a_boundary_before_more_speech_and_worker_loss_keeps_audio() {
    let mut rig = Rig::new(None);
    let (tx, rx) = mpsc::sync_channel(3);
    rig.command(UiToDsp::EnableTranscription(tx));
    let events = start(&mut rig, pair());
    let hit = acquire(&mut rig, &events, Input::Upper);
    for _ in 0..2 {
        assert!(
            matches!(rx.try_recv(), Ok(ChannelChanged(Some(m))) if std::sync::Arc::ptr_eq(&hit.transcript, &m))
        );
        assert!(matches!(rx.try_recv(), Ok(SquelchOpened)));
        assert!(matches!(rx.try_recv(), Ok(Samples(_))));
        read(&mut rig, 3, Input::Upper);
    }
    drop(rx);
    read(&mut rig, 3, Input::Upper);
    assert!(rig.state.transcription.tx.is_none());
    assert!(
        rig.state
            .bufs
            .audio
            .iter()
            .any(|frame| frame.l.abs() > PCM_FLOOR)
    );
    assert!(events.try_recv().is_err());
}

#[test]
fn a_full_queue_still_ends_the_hit_and_reports_failure() {
    let mut rig = Rig::new(None);
    let events = start(&mut rig, pair());
    let hit = acquire(&mut rig, &events, Input::Upper);
    for _ in 0..40 {
        rig.command(UiToDsp::RangeSearch(Command::Hold(hit.target)));
        rig.command(UiToDsp::RangeSearch(Command::Resume(hit.target)));
    }
    let changes: Vec<_> = events.try_iter().map(|e| e.kind).collect();
    assert!(
        matches!(changes.as_slice(), [.., Event::HitEnded {target, ..}, Event::Failed(reason)] if *target == hit.target && reason.contains("queue full"))
    );
    assert!(rig.state.scan.cluster.is_none() && rig.state.transcription.owner.is_none());
    assert_eq!(rig.state.bufs.audio.len(), 0);
}

#[test]
fn auto_squelch_waits_for_calibration_and_manual_ctcss_stays_parked() {
    let mut rig = Rig::new(None);
    rig.state.radio.set_auto_squelch_enabled(true);
    let tone = sdr_radio::af_chain::CtcssMode::Tone(123.0);
    rig.state.radio.set_ctcss_mode(tone).unwrap();
    let events = start(&mut rig, pair());
    read(&mut rig, 40, Input::Upper);
    assert!(hits(&events).is_empty());
    assert_eq!(
        acquire(&mut rig, &events, Input::Upper).target.frequency_hz,
        UPPER
    );
    stop(&mut rig, 1);
    assert_eq!(rig.state.radio.ctcss_mode(), tone);
    assert!(rig.state.radio.if_chain().auto_squelch_enabled());
}

#[test]
#[allow(clippy::cast_possible_truncation)]
fn rejected_voice_gate_never_owns_the_transcript() {
    use sdr_dsp::voice_squelch::VoiceSquelchMode;
    let mut rig = Rig::new(None);
    rig.state
        .radio
        .set_voice_squelch_mode(VoiceSquelchMode::Snr { threshold_db: 6.0 })
        .unwrap();
    let events = start(&mut rig, pair());
    let iq: Vec<_> = (0..RATE / 100)
        .map(|n| {
            let t = TAU * f64::from(n) / f64::from(RATE);
            let phase = f64::from(OFFSET) * t - DEVIATION_HZ / 5200.0 * (5200.0 * t).cos();
            let (q, i) = phase.sin_cos();
            Complex::new(i as f32, q as f32) * AMPLITUDE
        })
        .collect();
    feed(&mut rig, &iq.repeat(80));
    assert!(hits(&events).is_empty());
    assert!(rig.state.transcription.owner.is_none());
}

#[test]
fn saturated_status_queue_preserves_an_accepted_lockout_before_terminal_failure() {
    let mut rig = Rig::new(None);
    let events = start(&mut rig, pair());
    let hit = acquire(&mut rig, &events, Input::Upper);
    // Fill the regular 64 slots with transitions on the same valid target.
    for _ in 0..32 {
        rig.command(UiToDsp::RangeSearch(Command::Hold(hit.target)));
        rig.command(UiToDsp::RangeSearch(Command::Resume(hit.target)));
    }
    rig.command(UiToDsp::RangeSearch(Command::Lockout(hit.target)));
    let changes: Vec<_> = events.try_iter().map(|e| e.kind).collect();
    assert!(
        matches!(changes.as_slice(), [.., Event::HitEnded {target,..}, Event::LockedOut(UPPER), Event::Failed(reason)] if *target == hit.target && reason.contains("queue full"))
    );
    assert!(rig.state.scan.cluster.is_none() && rig.state.transcription.owner.is_none());
}

#[test]
fn muted_calls_have_bounded_live_measurements_without_fft_or_transcription() {
    let mut rig = Rig::new(None);
    rig.command(UiToDsp::SetVolume(0.0));
    rig.command(UiToDsp::SetFftEnabled(false));
    assert!(rig.state.transcription.tx.is_none());
    let events = start(&mut rig, pair());
    read(&mut rig, 20, Input::Quiet);
    assert!(events.take_progress().is_none());
    let hit = acquire(&mut rig, &events, Input::Lower);
    let first = events.take_progress().unwrap();
    assert_eq!(first.target, hit.target);
    assert!(first.active_samples > 0);
    // Many detector intervals without a single UI poll. A queue of
    // per-block measurements would already have stopped this receiver.
    read(&mut rig, 180, Input::Lower);
    read(&mut rig, 20, Input::Quiet);
    let last = events.take_progress().unwrap();
    assert!(last.active_samples > first.active_samples);
    assert!(last.peak_if_dbfs.is_some_and(f32::is_finite));
    assert!(events.take_progress().is_none());
    assert!(rig.state.scanner_active());
    stop(&mut rig, 1);
    let ends = events
        .try_iter()
        .filter_map(|e| match e.kind {
            Event::HitEnded {
                target,
                active_samples,
                last_open_sample,
                peak_if_dbfs,
                interrupted: true,
                ..
            } => Some((target, active_samples, last_open_sample, peak_if_dbfs)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        ends,
        [(
            hit.target,
            last.active_samples,
            last.last_open_sample,
            last.peak_if_dbfs
        )]
    );
}
