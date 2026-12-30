//! Voice verification on a busy NFM bookmark and a quiet neighbor.
use super::*;
use replay::Modulation::{self, Steady, Syllables};
use sdr_dsp::voice_squelch::VoiceSquelchMode::{self, Off, Snr, Syllabic};
use sdr_radio::af_chain::CtcssMode;
use sdr_scanner::ScannerState;
use sdr_transcription::TranscriptionInput;

mod replies;

const SNR: VoiceSquelchMode = Snr { threshold_db: 6.0 };
const SYLLABIC: VoiceSquelchMode = Syllabic { threshold: 0.15 };
const OUTSIDE: Modulation = Steady(4000.0);
const START: usize = 8;

struct Visit {
    rig: Rig,
    signal: mpsc::Sender<replay::Burst>,
    transcript: mpsc::Receiver<TranscriptionInput>,
}

impl Visit {
    fn new(
        mode: Mode,
        device: VoiceSquelchMode,
        setting: Option<VoiceSquelchMode>,
        tone: bool,
    ) -> Self {
        Self::with_hang(mode, device, setting, tone, HANG_MS)
    }

    fn with_hang(
        mode: Mode,
        device: VoiceSquelchMode,
        setting: Option<VoiceSquelchMode>,
        tone: bool,
        hang_ms: u32,
    ) -> Self {
        let (mut rig, _, signal) = receiver_at(f64::from(RATE));
        rig.state.bufs.iq.truncate(READ_LEN);
        rig.command(UiToDsp::SetVoiceSquelchMode(device));
        let (tx, transcript) = mpsc::sync_channel(512);
        rig.command(UiToDsp::EnableTranscription(tx));
        let mut channel = bookmark(OFFSET);
        channel.hang_ms = hang_ms;
        channel.voice_squelch = setting;
        channel.ctcss = tone.then_some(CtcssMode::Tone(118.8));
        start_windows(&mut rig, mode, channel);
        Self {
            rig,
            signal,
            transcript,
        }
    }

    fn send(&self, modulation: Modulation, tone_hz: Option<f64>, start: usize, end: usize) {
        self.signal
            .send(replay::Burst {
                hz: bookmark(OFFSET).key.frequency_hz,
                modulation,
                tone_hz,
                start: start * READ_LEN,
                end: end * READ_LEN,
            })
            .expect("connected replay");
    }

    fn read_muted(&mut self) {
        read_block(&mut self.rig);
        assert_silence(&self.rig.state);
        assert!(self.transcript.try_iter().all(|event| !matches!(
            event,
            TranscriptionInput::SquelchOpened | TranscriptionInput::Samples(_)
        )));
    }

    fn rejected(&mut self, limit: usize) -> usize {
        let center = self.rig.state.center_freq.to_bits();
        for read in 1..=limit {
            self.read_muted();
            let state = &self.rig.state;
            assert!(!matches!(
                state.scan.scanner.state(),
                ScannerState::Listening | ScannerState::Hanging
            ));
            if state.center_freq.to_bits() != center {
                return read;
            }
        }
        limit + 1
    }

    fn first_audio(&mut self, limit: usize) -> usize {
        let center = self.rig.state.center_freq.to_bits();
        for read in 1..=limit {
            read_block(&mut self.rig);
            let state = &self.rig.state;
            assert_eq!(state.center_freq.to_bits(), center, "left at read {read}");
            let mut opened = false;
            let mut samples = false;
            for event in self.transcript.try_iter() {
                match event {
                    TranscriptionInput::SquelchOpened => opened = true,
                    TranscriptionInput::Samples(_) => samples = true,
                    _ => (),
                }
            }
            if let Some(hz) = audible_owner(state) {
                assert_eq!(hz, bookmark(OFFSET).key.frequency_hz);
                assert!(opened && samples);
                return read;
            }
            assert!(!opened && !samples, "early transcription at read {read}");
        }
        limit + 1
    }
}

#[test]
fn an_out_of_band_carrier_cannot_hold_a_bookmark_or_open_transcription() {
    for mode in [Mode::Sequential, Mode::Cluster] {
        for (device, setting) in [(Off, Some(SNR)), (SNR, None)] {
            let mut scan = Visit::new(mode, device, setting, false);
            scan.send(OUTSIDE, None, START, 220);
            let departure = scan.rejected(100);
            if mode == Mode::Sequential {
                assert_eq!(departure, START + 35);
            }
            assert!(
                (START + 10..=100).contains(&departure),
                "{mode:?} left at read {departure}"
            );
        }
    }
}

#[test]
fn steady_tones_never_open_syllabic_audio_or_transcription() {
    for mode in [Mode::Sequential, Mode::Cluster] {
        for (device, setting, start, hz) in [
            (SYLLABIC, None, START, VOICE_HZ),
            (Off, Some(SYLLABIC), 0, 317.0),
            (Off, Some(SYLLABIC), START, 1_433.0),
            (SYLLABIC, None, 0, 2_537.0),
            (SYLLABIC, None, START, 4_000.0),
        ] {
            let mut scan = Visit::new(mode, device, setting, false);
            scan.send(Steady(hz), None, start, 220);
            let departure = scan.rejected(100);
            assert!(
                (start + 10..=100).contains(&departure),
                "{mode:?} {hz} Hz left at read {departure}"
            );
            if mode == Mode::Sequential {
                assert_eq!(departure, start + 35);
            }
            if start == START && setting.is_none() {
                // Exercise fresh detector state when the scan comes back.
                for _ in departure..200 {
                    scan.read_muted();
                }
            }
        }
    }
}

#[test]
fn accepted_voice_opens_audio_and_transcription_together() {
    for mode in [Mode::Sequential, Mode::Cluster] {
        for (device, setting, audio, start) in [
            (SNR, None, Steady(VOICE_HZ), START),
            (Off, Some(SYLLABIC), Syllables, START),
            (SYLLABIC, None, Syllables, 0),
        ] {
            let mut scan = Visit::new(mode, device, setting, false);
            scan.send(audio, None, start, 150);
            let first = scan.first_audio(45);
            if mode == Mode::Sequential {
                assert_eq!(first, start + 10, "first voice decision");
            }
            assert!(
                (start + 10..=45).contains(&first),
                "{mode:?} {audio:?} first at {first}"
            );
        }
    }
}

#[test]
fn sequential_off_and_snr_preserve_in_band_call_and_dwell_timing() {
    // A steady tone is intentional here. Only Syllabic checks cadence.
    for (voice, delay) in [(Off, 1), (SNR, 10)] {
        let mut scan = Visit::new(Mode::Sequential, voice, None, false);
        scan.send(Steady(VOICE_HZ), None, START, 150);
        assert_eq!(scan.first_audio(30), START + delay, "{voice:?}");

        let mut quiet = Visit::new(Mode::Sequential, voice, None, false);
        // 30 ms settling and 100 ms dwell on a quiet bookmark.
        assert_eq!(quiet.rejected(20), 13, "{voice:?}");
    }
}

#[test]
fn a_bookmark_can_disable_device_voice_filtering_without_extra_dwell() {
    let mut scan = Visit::new(Mode::Sequential, SNR, Some(Off), false);
    scan.send(OUTSIDE, None, START, 200);
    assert_eq!(scan.first_audio(20), START + 1);
    let mut silent = Visit::new(Mode::Sequential, SNR, None, false);
    assert_eq!(silent.rejected(20), 13);
}

#[test]
fn sequential_requires_both_the_requested_tone_and_voice() {
    for (tone, audio) in [(123.0, Steady(VOICE_HZ)), (118.8, OUTSIDE)] {
        let mut scan = Visit::new(Mode::Sequential, Off, Some(SNR), true);
        scan.send(audio, Some(tone), START, 230);
        assert!((START + 120..=START + 173).contains(&scan.rejected(200)));
    }
    let mut valid = Visit::new(Mode::Sequential, Off, Some(SNR), true);
    valid.send(Steady(VOICE_HZ), Some(118.8), START, 230);
    assert!((START + 120..=START + 173).contains(&valid.first_audio(200)));
}

#[test]
fn a_skipped_bookmark_cannot_lend_its_open_voice_gate_to_its_neighbor() {
    let mut scan = Visit::new(Mode::Sequential, SNR, None, false);
    scan.send(Steady(VOICE_HZ), None, START, 220);
    for _ in 0..30 {
        read_block(&mut scan.rig);
    }
    assert!(scan.rig.state.radio.voice_squelch_open());
    scan.rig
        .command(UiToDsp::LockoutScannerChannel(bookmark(OFFSET).key));
    assert_eq!(scan.rig.state.radio.voice_squelch_mode(), SNR);
    assert!(!scan.rig.state.radio.voice_squelch_open());
    scan.transcript.try_iter().for_each(drop);
    scan.signal
        .send(replay::Burst {
            hz: bookmark(-OFFSET).key.frequency_hz,
            modulation: OUTSIDE,
            tone_hz: None,
            start: 30 * READ_LEN,
            end: 220 * READ_LEN,
        })
        .expect("connected replay");
    assert!((10..=36).contains(&scan.rejected(40)));
}

fn call_until(end: usize) -> Visit {
    let mut scan = Visit::new(Mode::Sequential, SNR, None, false);
    scan.send(Steady(VOICE_HZ), None, START, end);
    for _ in 0..end {
        read_block(&mut scan.rig);
    }
    assert_eq!(
        audible_owner(&scan.rig.state),
        Some(bookmark(OFFSET).key.frequency_hz)
    );
    scan.transcript.try_iter().for_each(drop);
    scan
}

fn assert_muted_tail(event: Option<TranscriptionInput>) {
    assert!(matches!(event, Some(TranscriptionInput::Samples(pcm))
        if !pcm.is_empty() && pcm.iter().all(|&sample| sample == 0.0)));
}

#[test]
fn continuous_carrier_gets_the_voice_hold_then_exactly_the_configured_hang() {
    let mut scan = call_until(48);
    let center = scan.rig.state.center_freq.to_bits();
    scan.send(OUTSIDE, None, 48, 200);
    let closed = (1..=70)
        .find(|_| {
            read_block(&mut scan.rig);
            assert!(scan.rig.state.radio.if_chain().squelch_open());
            !scan.rig.state.radio.voice_squelch_open()
        })
        .expect("speech hold should expire");
    assert!((50..=60).contains(&closed), "closed on read {closed}");
    assert_eq!(scan.rig.state.scan.scanner.state(), ScannerState::Hanging);
    assert_silence(&scan.rig.state);
    // Auto Break needs the post-gate tail of the same transmission.
    // No second open or unfiltered audio may accompany that tail.
    let mut events = scan.transcript.try_iter();
    assert!(events.any(|event| matches!(event, TranscriptionInput::SquelchClosed)));
    assert_muted_tail(events.next());
    assert!(events.next().is_none());
    for read in 1..=4 {
        read_block(&mut scan.rig);
        assert_silence(&scan.rig.state);
        assert_muted_tail(scan.transcript.try_recv().ok());
        assert_eq!(scan.rig.state.center_freq.to_bits() == center, read < 4);
    }
    assert!(matches!(
        scan.transcript.try_recv(),
        Ok(TranscriptionInput::ChannelChanged(_))
    ));
}

fn reply(audio: Modulation) -> Visit {
    let mut scan = call_until(50);
    // Wait until the real IF gate closes, then return 40 ms into
    // the 50 ms hang, before a 100 ms decision can complete.
    let elapsed = (1..=15)
        .find(|_| {
            read_block(&mut scan.rig);
            scan.rig.state.scan.scanner.state() == ScannerState::Hanging
        })
        .expect("carrier dropped");
    for _ in 0..3 {
        read_block(&mut scan.rig);
    }
    assert!(
        scan.transcript
            .try_iter()
            .any(|event| matches!(event, TranscriptionInput::SquelchClosed))
    );
    scan.transcript.try_iter().for_each(drop);
    scan.send(audio, None, 50 + elapsed + 3, 190);
    scan
}

#[test]
fn a_new_carrier_in_the_reply_delay_must_supply_its_own_voice() {
    let mut valid = reply(Steady(VOICE_HZ));
    let read = valid.first_audio(20);
    assert!((10..=11).contains(&read), "valid reply first at {read}");
    let mut rejected = reply(OUTSIDE);
    let center = rejected.rig.state.center_freq.to_bits();
    let leave = (1..=40).find(|_| {
        rejected.read_muted();
        rejected.rig.state.center_freq.to_bits() != center
    });
    assert_eq!(leave, Some(35));
}

#[test]
fn strict_syllabic_filter_can_reject_a_busy_channel_and_move_on() {
    let strict = Syllabic { threshold: 0.5 };
    let mut scan = Visit::new(Mode::Sequential, strict, None, false);
    scan.send(OUTSIDE, None, START, 200);
    assert_eq!(scan.rejected(60), START + 35);
}
