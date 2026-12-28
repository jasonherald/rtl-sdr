//! Sequential must distinguish startup passthrough from a measured carrier.
use super::*;
use sdr_scanner::ScannerState;
use sdr_transcription::TranscriptionInput;

const PROFILES: [(f64, usize); 3] = [
    (200_000.0, READ_LEN), // 10 ms, the original reproduction
    (250_000.0, 16_384),   // 65.5 ms before the calibration cap
    (2_500_000.0, 2_500),  // 1 ms, calibration fits inside normal dwell
];

struct Visit {
    rig: Rig,
    cursor: Arc<AtomicUsize>,
    transcript: mpsc::Receiver<TranscriptionInput>,
}

fn visit(rate: f64, read_len: usize, onset: Option<usize>) -> Visit {
    let (mut rig, cursor, signal) = receiver_at(rate);
    let device = if rate.to_bits() == AIRSPY_RATE.to_bits() {
        SourceType::Airspy
    } else {
        SourceType::RtlSdr
    };
    configure(&mut rig, rate, device);
    rig.state.iq_buf.truncate(read_len);
    rig.command(UiToDsp::SetSquelchEnabled(false));
    rig.command(UiToDsp::SetAutoSquelch(true));
    let (tx, transcript) = mpsc::sync_channel(512);
    rig.command(UiToDsp::EnableTranscription(tx));
    let channel = bookmark(OFFSET);
    if let Some(start) = onset {
        signal
            .send(replay::Burst {
                modulation: replay::Modulation::Steady(VOICE_HZ),
                hz: channel.key.frequency_hz,
                tone_hz: None,
                start,
                end: samples(rate, 3000),
            })
            .expect("connected replay");
    }
    start_scan(&mut rig, Mode::Sequential, vec![channel, bookmark(-OFFSET)]);
    Visit {
        rig,
        cursor,
        transcript,
    }
}

impl Visit {
    fn quiet_block(&mut self) {
        let before = self.cursor.load(Ordering::Relaxed);
        read_block(&mut self.rig);
        assert!(self.cursor.load(Ordering::Relaxed) > before);
        let state = &self.rig.state;
        assert!(state.scanner_muted);
        assert_silence(state);
        assert!(matches!(
            state.scanner.state(),
            ScannerState::Retuning | ScannerState::Dwelling
        ));
        assert!(!self.rig.ui.try_iter().any(|msg| matches!(
            msg,
            DspToUi::ScannerStateChanged(ScannerState::Listening | ScannerState::Hanging)
        )));
        assert!(
            self.transcript
                .try_iter()
                .all(|event| matches!(event, TranscriptionInput::ChannelChanged(_)))
        );
    }
}

#[test]
fn manual_and_disabled_squelch_keep_their_normal_silent_dwell() {
    for manual in [false, true] {
        let mut scan = visit(f64::from(RATE), READ_LEN, None);
        scan.rig.command(UiToDsp::SetAutoSquelch(false));
        scan.rig.command(UiToDsp::SetSquelchEnabled(manual));
        let center = scan.rig.state.center_freq.to_bits();
        // 30 ms settle + 100 ms dwell, in 10 ms reads.
        for _ in 0..12 {
            scan.quiet_block();
            assert_eq!(scan.rig.state.center_freq.to_bits(), center);
        }
        scan.quiet_block();
        assert_ne!(scan.rig.state.center_freq.to_bits(), center);
    }
}

#[test]
fn silent_auto_squelch_rotates_without_audio_hang_or_transcription() {
    for (rate, read_len) in PROFILES {
        let mut scan = visit(rate, read_len, None);
        let mut previous = 0;
        let mut center = scan.rig.state.center_freq.to_bits();
        for _ in 0..3 {
            let mut ready = false;
            while scan.rig.state.center_freq.to_bits() == center {
                ready |= scan.rig.state.radio.if_chain().squelch_ready();
                scan.quiet_block();
                assert!(scan.cursor.load(Ordering::Relaxed) - previous <= samples(rate, 1200));
            }
            assert!(
                ready,
                "left before the first real threshold check at {rate}"
            );
            assert!(!scan.rig.state.radio.if_chain().squelch_ready());
            previous = scan.cursor.load(Ordering::Relaxed);
            center = scan.rig.state.center_freq.to_bits();
        }
    }
}

#[test]
fn a_call_during_or_just_after_calibration_can_own_audio_and_transcription() {
    for (rate, read_len) in PROFILES {
        let calibration = 50 * read_len.min(samples(rate, 20));
        for onset in [0, calibration + samples(rate, 30)] {
            let mut scan = visit(rate, read_len, Some(onset));
            let hz = bookmark(OFFSET).key.frequency_hz;
            let mut opens = 0;
            let mut pcm = false;
            for _ in 0..180 {
                read_block(&mut scan.rig);
                let state = &scan.rig.state;
                assert_eq!(state.center_freq.to_bits(), (hz as f64).to_bits());
                let ready = state.radio.if_chain().squelch_ready();
                for event in scan.transcript.try_iter() {
                    match event {
                        TranscriptionInput::SquelchOpened => opens += 1,
                        TranscriptionInput::Samples(_) => pcm = true,
                        _ => (),
                    }
                }
                if !ready {
                    assert!(state.scanner_muted && opens == 0 && !pcm);
                    assert_silence(state);
                }
                if let Some(owner) = audible_owner(state) {
                    assert_eq!(owner, hz);
                    assert!(ready && state.radio.if_chain().squelch_open());
                    assert_eq!(state.scanner.state(), ScannerState::Listening);
                    break;
                }
            }
            assert_eq!(opens, 1);
            assert!(pcm);
            assert_eq!(audible_owner(&scan.rig.state), Some(hz));
        }
    }
}

#[test]
fn restarting_auto_squelch_during_a_confirmed_call_keeps_the_channel() {
    // A full second of calibration on each pass, longer together than
    // one 1.73 s probe. The first confirmed call must renew the budget.
    let mut scan = visit(250_000.0, 16_384, Some(0));
    let center = scan.rig.state.center_freq.to_bits();
    let hz = bookmark(OFFSET).key.frequency_hz;
    let warmup = sdr_dsp::noise::NOISE_FLOOR_SETTLE_BLOCKS;
    for _ in 0..=warmup {
        read_block(&mut scan.rig);
    }
    assert_eq!(audible_owner(&scan.rig.state), Some(hz));
    scan.transcript.try_iter().for_each(drop);

    scan.rig.command(UiToDsp::SetAutoSquelch(true));
    for block in 1..=warmup {
        read_block(&mut scan.rig);
        let state = &scan.rig.state;
        assert_eq!(state.center_freq.to_bits(), center, "left on block {block}");
        assert_eq!(state.scanner.state(), ScannerState::Dwelling);
        assert!(state.scanner_muted && !state.radio.if_chain().squelch_ready());
        assert_silence(state);
    }
    assert!(matches!(
        scan.transcript.try_iter().collect::<Vec<_>>().as_slice(),
        [TranscriptionInput::SquelchClosed]
    ));
    read_block(&mut scan.rig);
    assert!(scan.rig.state.radio.if_chain().squelch_ready());
    assert_eq!(scan.rig.state.scanner.state(), ScannerState::Listening);
    assert_eq!(audible_owner(&scan.rig.state), Some(hz));
    assert!(matches!(
        scan.transcript.try_iter().collect::<Vec<_>>().as_slice(),
        [
            TranscriptionInput::SquelchOpened,
            TranscriptionInput::Samples(_)
        ]
    ));
}

#[test]
fn starting_calibration_in_hang_neither_streams_noise_nor_extends_the_reply_delay() {
    let mut scan = visit(f64::from(RATE), READ_LEN, Some(0));
    scan.rig.command(UiToDsp::SetAutoSquelch(false));
    scan.rig.command(UiToDsp::SetSquelchEnabled(true));
    let center = scan.rig.state.center_freq.to_bits();
    for _ in 0..20 {
        read_block(&mut scan.rig);
    }
    assert_eq!(scan.rig.state.scanner.state(), ScannerState::Listening);
    scan.rig.command(UiToDsp::SetSquelch(0.0));
    read_block(&mut scan.rig);
    assert_eq!(scan.rig.state.scanner.state(), ScannerState::Hanging);
    assert!(
        scan.transcript
            .try_iter()
            .any(|m| matches!(m, TranscriptionInput::SquelchClosed))
    );
    scan.transcript.try_iter().for_each(drop);
    scan.rig.command(UiToDsp::SetAutoSquelch(true));
    // The first 10 ms of a 50 ms hang elapsed on the closing block.
    for _ in 0..4 {
        read_block(&mut scan.rig);
        assert_silence(&scan.rig.state);
    }
    assert_ne!(scan.rig.state.center_freq.to_bits(), center);
    assert!(
        scan.transcript
            .try_iter()
            .all(|m| matches!(m, TranscriptionInput::ChannelChanged(_)))
    );
}

#[test]
fn skip_and_stop_take_effect_immediately_during_calibration() {
    for (rate, read_len) in PROFILES {
        let mut scan = visit(rate, read_len, Some(0));
        for _ in 0..5 {
            scan.quiet_block();
        }
        let before = scan.cursor.load(Ordering::Relaxed);
        scan.rig
            .command(UiToDsp::LockoutScannerChannel(bookmark(OFFSET).key));
        assert_eq!(
            scan.rig.state.center_freq.to_bits(),
            (bookmark(-OFFSET).key.frequency_hz as f64).to_bits()
        );
        assert_eq!(scan.cursor.load(Ordering::Relaxed), before);
        scan.quiet_block();
        let before = scan.cursor.load(Ordering::Relaxed);
        scan.rig.command(UiToDsp::SetScannerEnabled(false));
        assert!(!scan.rig.state.scanner.is_enabled());
        assert!(!scan.rig.state.scanner_muted);
        assert_eq!(scan.cursor.load(Ordering::Relaxed), before);
    }
}
