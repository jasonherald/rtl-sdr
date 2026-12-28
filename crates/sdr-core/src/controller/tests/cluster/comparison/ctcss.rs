//! A busy NFM carrier, its quiet neighbor and a quiet window one MHz away.
use super::*;
use sdr_radio::af_chain::CtcssMode;
use sdr_scanner::ScannerState;
use sdr_transcription::TranscriptionInput;

const AWAY: i32 = 1_000_000;
const TARGET: f32 = 118.8;
const CALL_START: usize = 8; // 80 ms into the visit, inside default dwell
const SLOW_RTL_RATE: f64 = 250_000.0;

fn receiver() -> (Rig, Arc<AtomicUsize>, mpsc::Sender<replay::Burst>) {
    let (mut rig, cursor, signal) = receiver_at(f64::from(RATE));
    rig.state.iq_buf.truncate(READ_LEN);
    (rig, cursor, signal)
}

fn receiver_at(rate: f64) -> (Rig, Arc<AtomicUsize>, mpsc::Sender<replay::Burst>) {
    let cursor = Arc::new(AtomicUsize::new(0));
    let (signal, rx) = mpsc::channel();
    let rig = Rig::live(|source| {
        Box::new(replay::Replay::sweeping(
            rate,
            cursor.clone(),
            source.tunes,
            rx,
        ))
    });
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
    start_windows(rig, mode, channel);
    hz
}

fn start_windows(rig: &mut Rig, mode: Mode, channel: ScannerChannel) {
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
        read_block(&mut rig);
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

fn slow_rtl_visit(auto: bool, tone_hz: f64) -> (bool, usize) {
    let (mut rig, cursor, signal) = receiver_at(SLOW_RTL_RATE);
    configure(&mut rig, SLOW_RTL_RATE, SourceType::RtlSdr);
    let full = rig.state.iq_buf.len();
    assert_eq!(full, 16_384);
    rig.state.radio.set_squelch_enabled(!auto);
    rig.state.radio.set_auto_squelch_enabled(auto);
    let mut channel = bookmark(OFFSET);
    channel.dwell_ms = 200;
    channel.ctcss = Some(CtcssMode::Tone(TARGET));
    let hz = channel.key.frequency_hz;
    signal
        .send(replay::Burst {
            hz,
            tone_hz: Some(tone_hz),
            start: 0,
            end: samples(SLOW_RTL_RATE, 2500),
        })
        .expect("connected replay");
    start_windows(&mut rig, Mode::Sequential, channel);
    let center = rig.state.center_freq.to_bits();
    loop {
        let ready = rig.state.radio.if_chain().squelch_ready();
        let before = cursor.load(Ordering::Relaxed);
        read_block(&mut rig);
        let elapsed = cursor.load(Ordering::Relaxed);
        assert!(elapsed > before && elapsed <= samples(SLOW_RTL_RATE, 2000));
        if ready || !auto {
            assert_eq!(elapsed - before, full, "full reads outside calibration");
        }
        if rig.state.center_freq.to_bits() != center {
            assert_silence(&rig.state);
            return (false, elapsed);
        }
        if let Some(owner) = audible_owner(&rig.state) {
            assert_eq!(owner, hz);
            assert!(rig.state.radio.if_chain().squelch_ready());
            assert!(rig.state.radio.ctcss_sustained());
            assert_eq!(rig.state.scanner.state(), ScannerState::Listening);
            return (true, elapsed);
        }
        assert_silence(&rig.state);
    }
}

#[test]
fn slow_rtl_reads_leave_time_for_auto_squelch_and_tone_confirmation() {
    let confirmation = samples(SLOW_RTL_RATE, 1200);
    let budget = samples(SLOW_RTL_RATE, 1730);
    for auto in [false, true] {
        let (heard, elapsed) = slow_rtl_visit(auto, 118.8);
        assert!(heard, "auto={auto} left after {elapsed} pairs");
        assert!((confirmation..=budget).contains(&elapsed));
        let (heard, elapsed) = slow_rtl_visit(auto, 120.0);
        assert!(!heard, "auto={auto} admitted hum");
        assert!((budget..budget + 16_384).contains(&elapsed));
    }
}

fn confirmed_call(mode: Mode) -> (Rig, mpsc::Sender<replay::Burst>) {
    let (mut rig, _, signal) = receiver();
    let mut channel = bookmark(OFFSET);
    channel.ctcss = Some(CtcssMode::Tone(TARGET));
    channel.hang_ms = 300;
    let hz = channel.key.frequency_hz;
    start_windows(&mut rig, mode, channel);
    signal
        .send(replay::Burst {
            hz,
            tone_hz: Some(118.8),
            start: CALL_START * READ_LEN,
            end: 170 * READ_LEN,
        })
        .expect("connected replay");
    for _ in 0..170 {
        read_block(&mut rig);
    }
    assert_eq!(audible_owner(&rig.state), Some(hz));
    (rig, signal)
}

fn read_block(rig: &mut Rig) {
    rig.state.audio_frames_written = 0;
    process_iq_block(&mut rig.state, &rig.tx, &rig.fft);
}

fn late_reply(mode: Mode, tone_hz: f64) -> (Rig, mpsc::Receiver<TranscriptionInput>) {
    let (mut rig, signal) = confirmed_call(mode);
    // Wait 250 ms into a 300 ms hang. The previous tone must be gone,
    // and the next one cannot finish confirming before the hang expires.
    for _ in 0..25 {
        read_block(&mut rig);
    }
    if mode == Mode::Sequential {
        assert_eq!(rig.state.scanner.state(), ScannerState::Hanging);
        assert!(!rig.state.radio.ctcss_sustained());
        assert!(!rig.state.ctcss_was_sustained);
    }
    signal
        .send(replay::Burst {
            hz: bookmark(OFFSET).key.frequency_hz,
            tone_hz: Some(tone_hz),
            start: 195 * READ_LEN,
            end: 420 * READ_LEN,
        })
        .expect("connected replay");
    let (tx, transcript) = mpsc::sync_channel(512);
    rig.command(UiToDsp::EnableTranscription(tx));
    (rig, transcript)
}

#[test]
fn a_matching_reply_can_finish_confirming_after_the_hang_deadline() {
    for mode in [Mode::Sequential, Mode::Cluster] {
        let (mut rig, transcript) = late_reply(mode, 118.8);
        let center = rig.state.center_freq.to_bits();
        let mut opened = false;
        for read in 1..=170 {
            read_block(&mut rig);
            opened |= check_transcript(&transcript, read < 120, read);
            assert_eq!(
                rig.state.center_freq.to_bits(),
                center,
                "{mode:?} left during the reply at {} ms",
                read * 10
            );
            if read < 120 {
                assert_silence(&rig.state);
            }
        }
        assert!(opened);
        assert_eq!(
            audible_owner(&rig.state),
            Some(bookmark(OFFSET).key.frequency_hz)
        );
    }
}

#[test]
fn a_wrong_reply_cannot_inherit_the_previous_call_or_extend_hang_forever() {
    for mode in [Mode::Sequential, Mode::Cluster] {
        let (mut rig, transcript) = late_reply(mode, 123.0);
        let center = rig.state.center_freq.to_bits();
        let departure = (1..=180).find(|&read| {
            read_block(&mut rig);
            assert_silence(&rig.state);
            assert!(!check_transcript(&transcript, true, read));
            rig.state.center_freq.to_bits() != center
        });
        assert!(
            matches!(departure, Some(120..=180)),
            "{mode:?} {departure:?}"
        );
    }
}

#[test]
fn skipping_a_confirmed_tone_drops_its_dc_and_gate_history_on_the_quiet_neighbor() {
    let (mut rig, _) = confirmed_call(Mode::Sequential);
    assert!(rig.state.radio.ctcss_sustained());
    rig.command(UiToDsp::LockoutScannerChannel(bookmark(OFFSET).key));
    assert_eq!(rig.state.radio.ctcss_mode(), CtcssMode::Off);
    assert!(!rig.state.radio.ctcss_sustained());
    for _ in 0..10 {
        read_block(&mut rig);
        assert_silence(&rig.state);
        assert!(rig.state.scanner_muted);
    }
    assert_eq!(rig.state.scanner.state(), ScannerState::Dwelling);
    assert!(!rig.state.radio.if_chain().squelch_open());
}
