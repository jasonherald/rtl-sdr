//! The diagnostic lines that the engine writes for the tone and voice
//! squelch. No test sleeps or claims a device.
use super::*;
use sdr_dsp::voice_squelch::VoiceSquelchMode;
use sdr_radio::af_chain::CtcssMode;
use sdr_types::DemodMode;
use sdr_types::diag;
use sdr_types::log_capture::{LogLine, capture};

const DIAGNOSTIC: &str = "info,diag=debug";

fn engine() -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (tx, rx) = mpsc::channel();
    let state = DspState::new(tx.clone()).unwrap();
    (state, tx, rx)
}

/// The values of `names` in `line`, which has the target and message given.
fn fields<'a, const N: usize>(
    line: &'a LogLine,
    (target, message): (&str, &str),
    names: [&str; N],
) -> [Option<&'a str>; N] {
    assert_eq!((&*line.target, &*line.message), (target, message));
    names.map(|name| line.field(name))
}

const GATE_LINE: (&str, &str) = (diag::GATE, "gate transition");

/// Gives the audio chain two seconds of a sine at `hz`, long enough for
/// either gate to decide, and then publishes the gates.
fn hear(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, hz: f32, amplitude: f32) {
    const SECONDS: usize = 2;
    /// What the NFM demodulator hands to the audio chain.
    const RATE_HZ: usize = 50_000;
    let demodulated_hz = state.radio.demod_config().af_sample_rate;
    assert_eq!(demodulated_hz.to_bits(), (RATE_HZ as f64).to_bits());
    let rate = RATE_HZ as f32;
    let audio: Vec<Stereo> = (0..RATE_HZ * SECONDS)
        .map(|i| amplitude * (std::f32::consts::TAU * hz * i as f32 / rate).sin())
        .map(|sample| Stereo::new(sample, sample))
        .collect();
    let mut out = vec![Stereo::default(); audio.len() * 2];
    state
        .radio
        .af_chain_mut()
        .process(&audio, &mut out)
        .unwrap();
    radio::publish_squelch_status(state, tx);
}

#[test]
fn a_tone_squelch_logs_each_open_and_close_with_its_tone_and_threshold() {
    const TONE_HZ: f32 = 100.0;
    let (mut state, tx, _rx) = engine();
    state.radio.set_mode(DemodMode::Nfm).unwrap();
    state
        .radio
        .set_ctcss_mode(CtcssMode::Tone(TONE_HZ))
        .unwrap();
    state.radio.set_ctcss_threshold(0.25).unwrap();
    let ((), lines) = capture(DIAGNOSTIC, || {
        hear(&mut state, &tx, TONE_HZ, 1.0);
        hear(&mut state, &tx, TONE_HZ, 1.0);
        hear(&mut state, &tx, TONE_HZ, 0.0);
    });
    let seen: Vec<_> = lines
        .iter()
        .map(|line| {
            let names = ["gate", "transition", "mode", "tone_hz", "threshold_ratio"];
            fields(line, GATE_LINE, names)
        })
        .collect();
    let expected = |transition| ["tone", transition, "tone", "100.0", "0.25"].map(Some);
    assert_eq!(seen, ["gating_on", "open", "closed"].map(expected));
}

#[test]
fn a_voice_squelch_logs_each_open_and_close_with_its_mode_and_threshold() {
    const VOICE_BAND_HZ: f32 = 1_000.0;
    let (mut state, tx, _rx) = engine();
    state.radio.set_mode(DemodMode::Nfm).unwrap();
    let mode = VoiceSquelchMode::Snr { threshold_db: 6.0 };
    state.radio.set_voice_squelch_mode(mode).unwrap();
    let ((), lines) = capture(DIAGNOSTIC, || {
        radio::publish_squelch_status(&mut state, &tx);
        hear(&mut state, &tx, VOICE_BAND_HZ, 1.0);
        hear(&mut state, &tx, VOICE_BAND_HZ, 0.0);
    });
    let seen: Vec<_> = lines
        .iter()
        .map(|line| {
            let names = [
                "gate",
                "transition",
                "mode",
                "threshold_db",
                "threshold_ratio",
            ];
            fields(line, GATE_LINE, names)
        })
        .collect();
    let expected = |transition| {
        [
            Some("voice"),
            Some(transition),
            Some("snr"),
            Some("6.0"),
            None,
        ]
    };
    assert_eq!(seen, ["gating_on", "open", "closed"].map(expected));
}

thread_local! {
    static SECONDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// A clock that only the test moves.
fn clock() -> std::time::Instant {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    *START.get_or_init(std::time::Instant::now) + Duration::from_secs(SECONDS.get())
}

/// Moves `gate` more often than a second has lines for. Then nothing moves
/// it, and a second passes. Returns the `transition` and `suppressed` of
/// each of its lines.
fn burst(
    gate: &str,
    moves: &mut dyn FnMut(&mut DspState, &mpsc::Sender<DspToUi>),
) -> Vec<(String, String)> {
    let (mut state, tx, _rx) = engine();
    state.clock = clock;
    state.radio.set_mode(DemodMode::Nfm).unwrap();
    let ((), lines) = capture(DIAGNOSTIC, || {
        moves(&mut state, &tx);
        radio::publish_squelch_status(&mut state, &tx);
        SECONDS.set(SECONDS.get() + 1);
        radio::publish_squelch_status(&mut state, &tx);
        radio::publish_squelch_status(&mut state, &tx);
    });
    let of_gate = |line: &LogLine| line.field("gate") == Some(gate);
    let value = |line: &LogLine, name| line.field(name).unwrap().to_owned();
    let values = |line: &LogLine| (value(line, "transition"), value(line, "suppressed"));
    lines
        .iter()
        .filter(|line| of_gate(line))
        .map(values)
        .collect()
}

#[test]
fn a_burst_of_the_tone_or_voice_gate_ends_with_its_last_state() {
    const MOVES: usize = diag::MAX_GATE_LINES_PER_WINDOW as usize + 1;
    const TONE_HZ: f32 = 100.0;
    let tone = burst("tone", &mut |state, tx| {
        let tone = CtcssMode::Tone(TONE_HZ);
        state.radio.set_ctcss_mode(tone).unwrap();
        for i in 0..MOVES {
            hear(state, tx, TONE_HZ, if i % 2 == 0 { 1.0 } else { 0.0 });
        }
    });
    let line = |(transition, suppressed): (&str, &str)| (transition.into(), suppressed.into());
    let first = ["gating_on", "open", "closed", "open", "closed"].map(|name| (name, "0"));
    assert_eq!(tone[..MOVES - 1], first.map(line));
    assert_eq!(tone[MOVES - 1..], [line(("still_closed", "2"))]);

    let voice = burst("voice", &mut |state, tx| {
        for i in 0..MOVES {
            // A new detector starts closed, and no detector is open.
            let closed = VoiceSquelchMode::Snr { threshold_db: 6.0 };
            let mode = if i % 2 == 0 {
                closed
            } else {
                VoiceSquelchMode::Off
            };
            state.radio.set_voice_squelch_mode(mode).unwrap();
            radio::publish_squelch_status(state, tx);
        }
    });
    let first = [
        "gating_on",
        "gating_off",
        "gating_on",
        "gating_off",
        "gating_on",
    ];
    assert_eq!(voice[..MOVES - 1], first.map(|name| line((name, "0"))));
    assert_eq!(voice[MOVES - 1..], [line(("gating_off", "1"))]);
}

/// A closed gate that is switched off lets audio through with no edge.
#[test]
fn a_tone_or_voice_gate_that_is_switched_off_while_closed_is_logged() {
    let (mut state, tx, _rx) = engine();
    state.radio.set_mode(DemodMode::Nfm).unwrap();
    let mut set = |tone, voice| {
        let ((), lines) = capture("diag=debug", || {
            state.radio.set_ctcss_mode(tone).unwrap();
            state.radio.set_voice_squelch_mode(voice).unwrap();
            radio::publish_squelch_status(&mut state, &tx);
            radio::publish_squelch_status(&mut state, &tx);
        });
        let names = ["gate", "transition", "mode"];
        let of = |line| fields(line, GATE_LINE, names).map(|value| value.unwrap().to_owned());
        lines.iter().map(of).collect::<Vec<_>>()
    };
    let on = set(
        CtcssMode::Tone(100.0),
        VoiceSquelchMode::Snr { threshold_db: 6.0 },
    );
    assert_eq!(
        on,
        [["tone", "gating_on", "tone"], ["voice", "gating_on", "snr"]]
    );
    let off = set(CtcssMode::Off, VoiceSquelchMode::Off);
    assert_eq!(
        off,
        [
            ["tone", "gating_off", "off"],
            ["voice", "gating_off", "off"]
        ]
    );
}

/// The syllabic detector compares a ratio, the SNR detector decibels.
#[test]
fn a_voice_gate_line_has_the_threshold_of_its_detector() {
    const SYLLABIC_THRESHOLD: f32 = 0.25;
    const SNR_THRESHOLD_DB: f32 = 6.0;
    let (mut state, tx, _rx) = engine();
    state.radio.set_mode(DemodMode::Nfm).unwrap();
    let mut switch_to = |voice| {
        let ((), lines) = capture(DIAGNOSTIC, || {
            state.radio.set_voice_squelch_mode(voice).unwrap();
            radio::publish_squelch_status(&mut state, &tx);
        });
        let names = ["transition", "mode", "threshold_ratio", "threshold_db"];
        let of = |line| fields(line, GATE_LINE, names).map(|value| value.map(str::to_owned));
        lines.iter().map(of).collect::<Vec<_>>()
    };
    let text = |value: &str| Some(value.to_owned());
    let syllabic = switch_to(VoiceSquelchMode::Syllabic {
        threshold: SYLLABIC_THRESHOLD,
    });
    assert_eq!(
        syllabic,
        [[text("gating_on"), text("syllabic"), text("0.25"), None]]
    );
    let off = switch_to(VoiceSquelchMode::Off);
    assert_eq!(off, [[text("gating_off"), text("off"), None, None]]);
    let snr = switch_to(VoiceSquelchMode::Snr {
        threshold_db: SNR_THRESHOLD_DB,
    });
    assert_eq!(snr, [[text("gating_on"), text("snr"), None, text("6.0")]]);
}

/// A mode change builds new gates, and tells the UI nothing.
#[test]
fn a_mode_change_that_closes_an_open_tone_gate_is_logged() {
    const TONE_HZ: f32 = 100.0;
    let (mut state, tx, _rx) = engine();
    state.radio.set_mode(DemodMode::Nfm).unwrap();
    state
        .radio
        .set_ctcss_mode(CtcssMode::Tone(TONE_HZ))
        .unwrap();
    hear(&mut state, &tx, TONE_HZ, 1.0);
    let ((), lines) = capture("diag=debug", || {
        handle_command(&mut state, &tx, UiToDsp::SetDemodMode(DemodMode::Am));
    });
    let [line] = <[LogLine; 1]>::try_from(lines).expect("one transition");
    assert_eq!(
        fields(&line, GATE_LINE, ["gate", "transition"]),
        ["tone", "closed"].map(Some)
    );
}

#[test]
fn quiet_gates_log_nothing_and_read_no_clock() {
    let (mut state, tx, _rx) = engine();
    state.clock = || unreachable!("no edge, and none was suppressed");
    let ((), lines) = capture(DIAGNOSTIC, || {
        radio::publish_squelch_status(&mut state, &tx);
    });
    assert!(lines.is_empty(), "{lines:?}");
}

#[test]
fn nothing_is_computed_for_a_log_line_when_debug_is_off() {
    const TONE_HZ: f32 = 100.0;
    let (mut state, tx, rx) = engine();
    state.clock = || unreachable!("the time is read for a line only");
    state.radio.set_mode(DemodMode::Nfm).unwrap();
    let tone = CtcssMode::Tone(TONE_HZ);
    state.radio.set_ctcss_mode(tone).unwrap();
    hear(&mut state, &tx, TONE_HZ, 1.0);
    let ((), lines) = capture("info", || hear(&mut state, &tx, TONE_HZ, 0.0));
    assert!(lines.is_empty(), "{lines:?}");
    let told = |event: &DspToUi| matches!(event, DspToUi::CtcssSustainedChanged(_));
    assert_eq!(drain(&rx).iter().filter(|event| told(event)).count(), 2);
}
