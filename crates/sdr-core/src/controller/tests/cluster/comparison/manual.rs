//! Reuse the tunable IQ replay with both scanners disabled (#1169).
use super::*;
use sdr_dsp::voice_squelch::VoiceSquelchMode;
use sdr_radio::af_chain::CtcssMode;

const FIRST: u32 = CENTER.strict_add_signed(OFFSET);
const SECOND: u32 = FIRST.strict_add_signed(AWAY);
const GATE: CtcssMode = CtcssMode::Tone(118.8);

fn transmit(tx: &mpsc::Sender<replay::Burst>, hz: u32, tone: f64, voice: f64) {
    tx.send(replay::Burst {
        hz: u64::from(hz),
        modulation: replay::Modulation::Steady(voice),
        tone_hz: Some(tone),
        start: samples(f64::from(RATE), ONSET_MS),
        end: usize::MAX,
    })
    .unwrap();
}

fn manual(gate: CtcssMode) -> (Rig, mpsc::Sender<replay::Burst>) {
    let (mut rig, _, signal) = receiver_at(f64::from(RATE));
    rig.state.bufs.iq.truncate(READ_LEN);
    rig.command(tune_request(f64::from(FIRST)));
    rig.command(UiToDsp::SetCtcssMode(gate));
    transmit(&signal, FIRST, 118.8, VOICE_HZ);
    (rig, signal)
}

fn read(rig: &mut Rig, blocks: usize) {
    for _ in 0..blocks {
        read_block(rig);
        assert!(rig.state.diag.audio_frames_written > 0);
    }
}

fn assert_audible(rig: &Rig) {
    let frames = rig.state.diag.audio_frames_written as usize;
    assert!(
        rig.state.bufs.audio[..frames]
            .iter()
            .any(|s| s.l.abs() > PCM_FLOOR)
    );
}

fn tone_edges(rig: &Rig) -> Vec<bool> {
    rig.ui
        .try_iter()
        .filter_map(|event| match event {
            DspToUi::CtcssSustainedChanged(open) => Some(open),
            _ => None,
        })
        .collect()
}

fn sustained() -> (Rig, mpsc::Sender<replay::Burst>) {
    let (mut rig, signal) = manual(GATE);
    read(&mut rig, 200);
    assert_audible(&rig);
    assert_eq!(tone_edges(&rig), [true]);
    (rig, signal)
}

#[test]
fn manual_center_change_mutes_a_wrong_tone_from_the_first_block() {
    let (mut rig, signal) = sustained();
    rig.command(tune_request(f64::from(SECOND)));
    assert_eq!(tone_edges(&rig), [false], "close before more IQ arrives");
    transmit(&signal, SECOND, 123.0, VOICE_HZ);
    for _ in 0..160 {
        read(&mut rig, 1);
        assert_silence(&rig.state);
    }
    assert_eq!(tone_edges(&rig), Vec::<bool>::new());
    assert_eq!(rig.state.radio.ctcss_mode(), GATE);
    transmit(&signal, SECOND, 118.8, VOICE_HZ);
    read(&mut rig, 170);
    assert_audible(&rig);
    assert_eq!(tone_edges(&rig), [true]);
}

#[test]
fn a_vfo_move_discards_both_partial_and_sustained_tone_history() {
    // 990 ms leaves two hits and a partial window. 2 s opens the gate.
    for blocks in [99, 200] {
        let (mut rig, signal) = manual(GATE);
        read(&mut rig, blocks);
        assert_eq!(rig.state.radio.ctcss_sustained(), blocks == 200);
        rig.command(UiToDsp::SetVfoOffset(-f64::from(OFFSET)));
        transmit(&signal, CENTER, 118.8, VOICE_HZ);
        for _ in 0..119 {
            read(&mut rig, 1);
            assert_silence(&rig.state);
        }
        read(&mut rig, 42);
        assert_audible(&rig);
        let expected: &[bool] = if blocks == 200 {
            &[true, false, true]
        } else {
            &[true]
        };
        assert_eq!(tone_edges(&rig), expected);
    }
}

#[test]
fn a_repeated_tune_or_recenter_keeps_the_call_and_its_dropout_hysteresis() {
    let (mut rig, signal) = manual(GATE);
    rig.command(tune_request(f64::from(CENTER)));
    rig.command(UiToDsp::SetVfoOffset(f64::from(OFFSET)));
    read(&mut rig, 200);
    assert_audible(&rig);
    rig.command(UiToDsp::SetVfoOffset(f64::from(OFFSET)));
    rig.command(tune_request(f64::from(FIRST)));
    rig.command(tune_request(f64::from(FIRST)));
    transmit(&signal, FIRST, 123.0, VOICE_HZ);
    read(&mut rig, 100);
    assert_audible(&rig);
    assert_eq!(tone_edges(&rig), [true]);
    read(&mut rig, 30);
    assert_silence(&rig.state);
    assert_eq!(tone_edges(&rig), [false]);
}

#[test]
fn clearing_an_offset_at_the_same_center_changes_the_received_station() {
    let (mut rig, _) = manual(GATE);
    rig.command(tune_request(f64::from(CENTER)));
    rig.command(UiToDsp::SetVfoOffset(f64::from(OFFSET)));
    read(&mut rig, 200);
    assert_audible(&rig);
    rig.command(tune_request(f64::from(CENTER)));
    assert_eq!(tone_edges(&rig), [true, false]);
    assert!(!rig.state.radio.ctcss_sustained());
}

#[test]
fn narrowing_the_span_only_closes_the_gate_when_it_moves_the_vfo() {
    let (mut rig, signal) = manual(GATE);
    let offset = 40_000;
    rig.command(UiToDsp::SetVfoOffset(f64::from(offset)));
    transmit(&signal, FIRST + offset, 118.8, VOICE_HZ);
    read(&mut rig, 200);
    assert_audible(&rig);
    rig.command(UiToDsp::SetDecimation(2));
    assert!(rig.state.radio.ctcss_sustained());
    rig.command(UiToDsp::SetDecimation(4));
    assert_eq!(
        rig.state.channel.vfo_offset.to_bits(),
        25_000.0_f64.to_bits()
    );
    assert!(!rig.state.radio.ctcss_sustained());
    assert_eq!(tone_edges(&rig), [true, false]);
}

#[test]
fn changing_the_converter_forgets_tone_evidence_but_keeps_the_threshold() {
    let (mut rig, _) = manual(GATE);
    rig.command(UiToDsp::SetCtcssThreshold(0.12));
    read(&mut rig, 200);
    rig.command(UiToDsp::SetConverterOffset(0.0));
    assert!(rig.state.radio.ctcss_sustained());
    rig.command(UiToDsp::SetConverterOffset(120_000_000.0));
    assert_eq!(tone_edges(&rig), [true, false]);
    assert_eq!(
        rig.state.radio.ctcss_threshold().to_bits(),
        0.12_f32.to_bits()
    );
}

#[test]
fn rejection_keeps_the_call_but_a_successful_retry_requires_a_fresh_tone() {
    for device in [SourceType::Airspy, SourceType::RtlSdr, SourceType::RtlTcp] {
        let (mut rig, signal) = sustained();
        rig.state.source_type = device;
        rig.reject
            .send(SourceError::TuneFailed("refused".into()))
            .unwrap();
        rig.command(tune_request(f64::from(SECOND)));
        assert_eq!(rig.state.center_freq.to_bits(), f64::from(FIRST).to_bits());
        read(&mut rig, 5);
        assert_audible(&rig);
        assert_eq!(tone_edges(&rig), Vec::<bool>::new());
        rig.command(tune_request(f64::from(SECOND)));
        transmit(&signal, SECOND, 123.0, VOICE_HZ);
        read(&mut rig, 5);
        assert_silence(&rig.state);
        assert_eq!(tone_edges(&rig), [false]);
    }
}

#[test]
fn no_tone_gate_preserves_audio_filters_but_cannot_carry_a_voice_hold() {
    let (mut rig, signal) = manual(CtcssMode::Off);
    rig.command(UiToDsp::SetHighPass(true));
    read(&mut rig, 25);
    assert_audible(&rig);
    rig.command(tune_request(f64::from(SECOND)));
    transmit(&signal, SECOND, 123.0, VOICE_HZ);
    read(&mut rig, 5);
    assert_audible(&rig);
    let snr = VoiceSquelchMode::Snr { threshold_db: 6.0 };
    rig.command(UiToDsp::SetVoiceSquelchMode(snr));
    read(&mut rig, 20);
    assert!(rig.state.radio.voice_squelch_open());
    assert_eq!(tone_edges(&rig), Vec::<bool>::new());
    rig.command(tune_request(f64::from(FIRST)));
    assert!(
        rig.ui
            .try_iter()
            .any(|msg| matches!(msg, DspToUi::VoiceSquelchOpenChanged(false)))
    );
    transmit(&signal, FIRST, 123.0, 4000.0);
    read(&mut rig, 5);
    assert_silence(&rig.state);
    assert_eq!(rig.state.radio.voice_squelch_mode(), snr);
    assert!(rig.state.radio.af_chain().high_pass_enabled());
    assert_eq!(tone_edges(&rig), Vec::<bool>::new());
}
