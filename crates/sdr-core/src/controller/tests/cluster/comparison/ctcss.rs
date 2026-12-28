//! A busy NFM carrier, its quiet neighbor and a quiet window one MHz away.
use super::*;
use sdr_radio::af_chain::CtcssMode;
use sdr_scanner::ScannerState;
use sdr_transcription::TranscriptionInput;

const AWAY: i32 = 1_000_000;
const TARGET: f32 = 118.8;
const CALL_START: usize = 8; // 80 ms into the visit, inside default dwell

fn receiver() -> (Rig, Arc<AtomicUsize>, mpsc::Sender<replay::Burst>) {
    let cursor = Arc::new(AtomicUsize::new(0));
    let (signal, rx) = mpsc::channel();
    let mut rig = Rig::live(|source| {
        Box::new(replay::Replay::sweeping(
            f64::from(RATE),
            cursor.clone(),
            source.tunes,
            rx,
        ))
    });
    rig.state.iq_buf.truncate(READ_LEN);
    (rig, cursor, signal)
}

fn start_call(
    rig: &mut Rig,
    signal: &mpsc::Sender<replay::Burst>,
    mode: Mode,
    tone_hz: Option<f64>,
    gate: CtcssMode,
) -> u64 {
    let mut channel = bookmark(OFFSET);
    channel.ctcss = Some(gate);
    let hz = channel.key.frequency_hz;
    signal
        .send(replay::Burst {
            hz,
            tone_hz,
            start: CALL_START * READ_LEN,
            end: 220 * READ_LEN,
        })
        .expect("connected replay");
    start_scan(
        rig,
        mode,
        vec![
            channel,
            bookmark(-OFFSET),
            bookmark(AWAY - OFFSET),
            bookmark(AWAY + OFFSET),
        ],
    );
    hz
}

fn check_transcript(rx: &mpsc::Receiver<TranscriptionInput>, muted: bool, read: usize) -> bool {
    let mut opened = false;
    for event in rx.try_iter() {
        match event {
            TranscriptionInput::SquelchOpened => {
                assert!(!muted, "transcription opened at read {read}");
                opened = true;
            }
            TranscriptionInput::Samples(_) => assert!(!muted),
            _ => (),
        }
    }
    opened
}

fn replay_tone(mode: Mode, tone_hz: Option<f64>, gate: CtcssMode, expect_audio: bool) {
    let (mut rig, cursor, signal) = receiver();
    let (tx, transcript) = mpsc::sync_channel(512);
    rig.command(UiToDsp::EnableTranscription(tx));
    let hz = start_call(&mut rig, &signal, mode, tone_hz, gate);
    let mut first = None;
    let mut advanced = false;
    let mut opened = false;
    for read in 1..=200 {
        rig.state.audio_frames_written = 0;
        process_iq_block(&mut rig.state, &rig.tx, &rig.fft);
        assert_eq!(cursor.load(Ordering::Relaxed), read * READ_LEN);
        assert!(rig.state.scanner_active());
        let muted = !expect_audio || (gate != CtcssMode::Off && read < CALL_START + 120);
        if muted {
            assert_silence(&rig.state);
            assert!(
                !matches!(
                    rig.state.scanner.state(),
                    ScannerState::Listening | ScannerState::Hanging
                ),
                "{mode:?} held at {} ms on {tone_hz:?}",
                read * 10
            );
        }
        opened |= check_transcript(&transcript, muted, read);
        if let Some(owner) = audible_owner(&rig.state) {
            assert_eq!(owner, hz);
            first.get_or_insert(read);
        }
        if rig.state.center_freq > f64::from(CENTER) + f64::from(AWAY) / 2.0 {
            advanced = true;
            break;
        }
    }
    assert_eq!(advanced, !expect_audio, "{mode:?} {tone_hz:?}");
    assert_eq!(first.is_some(), expect_audio, "{mode:?} {tone_hz:?}");
    assert_eq!(opened, expect_audio, "{mode:?} {tone_hz:?}");
    if let Some(read) = first {
        let limit = if gate == CtcssMode::Off { 20 } else { 175 };
        assert!(read <= limit, "{mode:?} first audio at {} ms", read * 10);
    }
}

#[test]
fn sequential_rejects_hum_wrong_and_missing_tones_without_holding_the_channel() {
    for hz in [Some(123.0), Some(120.0), None] {
        replay_tone(Mode::Sequential, hz, CtcssMode::Tone(TARGET), false);
    }
}

#[test]
fn cluster_rejects_hum_wrong_and_missing_tones_without_holding_the_window() {
    for hz in [Some(120.0), Some(123.0), None] {
        replay_tone(Mode::Cluster, hz, CtcssMode::Tone(TARGET), false);
    }
}

#[test]
fn both_modes_pass_a_matching_call_and_do_not_delay_ungated_audio() {
    for mode in [Mode::Sequential, Mode::Cluster] {
        replay_tone(mode, Some(118.8), CtcssMode::Tone(TARGET), true);
        replay_tone(mode, Some(120.0), CtcssMode::Off, true);
    }
}

#[test]
fn a_wrong_reply_cannot_inherit_the_previous_call_during_sequential_hang() {
    let (mut rig, _, signal) = receiver();
    let mut channel = bookmark(OFFSET);
    channel.ctcss = Some(CtcssMode::Tone(TARGET));
    channel.hang_ms = 2_000;
    let hz = channel.key.frequency_hz;
    start_scan(&mut rig, Mode::Sequential, vec![channel, bookmark(-OFFSET)]);
    let send = |tone_hz, start, end| {
        signal
            .send(replay::Burst {
                hz,
                tone_hz: Some(tone_hz),
                start: start * READ_LEN,
                end: end * READ_LEN,
            })
            .expect("connected replay");
    };
    send(118.8, CALL_START, 170);
    for _ in 0..170 {
        process_iq_block(&mut rig.state, &rig.tx, &rig.fft);
    }
    assert_eq!(rig.state.scanner.state(), ScannerState::Listening);
    assert!(rig.state.radio.ctcss_sustained());
    // Allow 200 ms for the IF to close, well below the tone release time.
    for _ in 0..20 {
        process_iq_block(&mut rig.state, &rig.tx, &rig.fft);
    }
    assert_eq!(rig.state.scanner.state(), ScannerState::Hanging);
    assert!(!rig.state.radio.ctcss_sustained());
    assert!(!rig.state.ctcss_was_sustained);
    send(123.0, 190, 240);
    for _ in 0..50 {
        rig.state.audio_frames_written = 0;
        process_iq_block(&mut rig.state, &rig.tx, &rig.fft);
        assert_eq!(rig.state.scanner.state(), ScannerState::Hanging);
        assert_silence(&rig.state);
    }
    assert!(rig.state.radio.if_chain().squelch_open());
}
