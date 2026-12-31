//! Radio setters that can refuse a value. A refusal is reported to the UI
//! and leaves the setting the user already had in force.
use super::*;
use sdr_dsp::voice_squelch::VoiceSquelchMode;
use sdr_radio::af_chain::CtcssMode;
use sdr_types::DemodMode;

/// A frequency that is not in the CTCSS tone table.
const UNKNOWN_CTCSS_TONE_HZ: f32 = 101.0;
/// The CTCSS detector takes thresholds in (0, 1].
const CTCSS_THRESHOLD_ABOVE_RANGE: f32 = 1.5;
/// The noise blanker takes levels from 1.0 up.
const NB_LEVEL_BELOW_RANGE: f32 = 0.5;
const NB_LEVEL_IN_RANGE: f32 = 2.0;
const SYLLABIC_THRESHOLD: f32 = 0.2;
const RETUNED_SYLLABIC_THRESHOLD: f32 = 0.35;

fn stopped() -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (tx, rx) = mpsc::channel();
    let state = DspState::new(tx.clone()).unwrap();
    (state, tx, rx)
}

/// The single error a refused setter reports.
fn only_error(rx: &mpsc::Receiver<DspToUi>) -> String {
    let mut errors = error_messages(rx);
    assert_eq!(errors.len(), 1, "{errors:?}");
    errors.remove(0)
}

fn syllabic(threshold: f32) -> VoiceSquelchMode {
    VoiceSquelchMode::Syllabic { threshold }
}

#[test]
fn an_unknown_ctcss_tone_is_refused_and_the_mode_kept() {
    let (mut state, tx, rx) = stopped();
    let before = state.radio.ctcss_mode();

    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetCtcssMode(CtcssMode::Tone(UNKNOWN_CTCSS_TONE_HZ)),
    );

    assert!(only_error(&rx).starts_with("CTCSS mode failed:"));
    assert_eq!(state.radio.ctcss_mode(), before);
}

#[test]
fn a_ctcss_threshold_above_range_is_refused_and_the_threshold_kept() {
    let (mut state, tx, rx) = stopped();
    let before = state.radio.ctcss_threshold();

    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetCtcssThreshold(CTCSS_THRESHOLD_ABOVE_RANGE),
    );

    assert!(only_error(&rx).starts_with("CTCSS threshold failed:"));
    assert_eq!(state.radio.ctcss_threshold().to_bits(), before.to_bits());
}

#[test]
fn a_voice_squelch_mode_with_a_bad_threshold_is_refused_and_the_mode_kept() {
    let (mut state, tx, rx) = stopped();
    let before = state.radio.voice_squelch_mode();

    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetVoiceSquelchMode(syllabic(f32::NAN)),
    );

    assert!(only_error(&rx).starts_with("Voice squelch failed:"));
    assert_eq!(state.radio.voice_squelch_mode(), before);
}

#[test]
fn a_voice_squelch_threshold_updates_the_mode_in_force() {
    let (mut state, tx, rx) = stopped();
    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetVoiceSquelchMode(syllabic(SYLLABIC_THRESHOLD)),
    );

    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetVoiceSquelchThreshold(RETUNED_SYLLABIC_THRESHOLD),
    );

    assert_eq!(error_messages(&rx), Vec::<String>::new());
    assert_eq!(
        state.radio.voice_squelch_mode(),
        syllabic(RETUNED_SYLLABIC_THRESHOLD)
    );
}

#[test]
fn a_bad_voice_squelch_threshold_is_refused_and_the_threshold_kept() {
    let (mut state, tx, rx) = stopped();
    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetVoiceSquelchMode(syllabic(SYLLABIC_THRESHOLD)),
    );

    handle_command(&mut state, &tx, UiToDsp::SetVoiceSquelchThreshold(f32::NAN));

    assert!(only_error(&rx).starts_with("Voice squelch threshold failed:"));
    assert_eq!(
        state.radio.voice_squelch_mode(),
        syllabic(SYLLABIC_THRESHOLD)
    );
}

#[test]
fn a_noise_blanker_level_in_range_is_accepted_without_an_error() {
    let (mut state, tx, rx) = stopped();

    handle_command(&mut state, &tx, UiToDsp::SetNbLevel(NB_LEVEL_IN_RANGE));

    assert_eq!(error_messages(&rx), Vec::<String>::new());
}

#[test]
fn a_noise_blanker_level_below_range_is_refused() {
    let (mut state, tx, rx) = stopped();

    handle_command(&mut state, &tx, UiToDsp::SetNbLevel(NB_LEVEL_BELOW_RANGE));

    assert!(only_error(&rx).starts_with("NB level failed:"));
}

/// #1240 — the UI sends each switch once, so the engine must bring it back
/// after a mode that does not allow it.
#[test]
fn the_switches_of_the_if_chain_return_after_a_mode_that_does_not_allow_them() {
    const QUIET_IF_SAMPLES: usize = 1_024;
    let (mut state, tx, _rx) = stopped();
    for cmd in [
        UiToDsp::SetDemodMode(DemodMode::Nfm),
        UiToDsp::SetSquelchEnabled(true),
        UiToDsp::SetFmIfNrEnabled(true),
        UiToDsp::SetNbEnabled(true),
        UiToDsp::SetDemodMode(DemodMode::Cw),
    ] {
        handle_command(&mut state, &tx, cmd);
    }
    let chain = state.radio.if_chain();
    assert!(!chain.squelch_active() && !chain.fm_if_nr_enabled() && !chain.nb_enabled());

    handle_command(&mut state, &tx, UiToDsp::SetDemodMode(DemodMode::Am));
    assert!(state.radio.if_chain().nb_enabled(), "noise blanker in AM");

    handle_command(&mut state, &tx, UiToDsp::SetDemodMode(DemodMode::Nfm));
    let quiet = vec![Complex::default(); QUIET_IF_SAMPLES];
    let mut audio = vec![sdr_types::Stereo::default(); state.radio.max_output_samples(quiet.len())];
    state.radio.process(&quiet, &mut audio).expect("a block");
    let chain = state.radio.if_chain();
    assert!(chain.fm_if_nr_enabled(), "FM IF noise reduction in NFM");
    assert!(!chain.squelch_open(), "the squelch gates a quiet channel");
}

/// #1242 — auto-squelch follows the same rule, and calibrates again.
#[test]
fn auto_squelch_gates_again_after_a_mode_without_squelch() {
    const IF_SAMPLES: usize = 1_024;
    const BACKGROUND: Complex = Complex { re: 0.01, im: 0.0 };
    const BLOCKS: u32 = sdr_dsp::noise::NOISE_FLOOR_SETTLE_BLOCKS + 1;
    let (mut state, tx, _rx) = stopped();
    handle_command(&mut state, &tx, UiToDsp::SetDemodMode(DemodMode::Nfm));
    handle_command(&mut state, &tx, UiToDsp::SetAutoSquelch(true));
    handle_command(&mut state, &tx, UiToDsp::SetDemodMode(DemodMode::Cw));
    assert!(!state.radio.if_chain().squelch_active(), "no gate in CW");

    handle_command(&mut state, &tx, UiToDsp::SetDemodMode(DemodMode::Nfm));
    assert!(state.radio.if_chain().squelch_active(), "a gate in NFM");
    let input = vec![BACKGROUND; IF_SAMPLES];
    let mut audio = vec![sdr_types::Stereo::default(); state.radio.max_output_samples(IF_SAMPLES)];
    for _ in 0..BLOCKS {
        state.radio.process(&input, &mut audio).expect("a block");
    }
    // Then the background stops.
    let quiet = vec![Complex::default(); IF_SAMPLES];
    state.radio.process(&quiet, &mut audio).expect("a block");
    let gate = state.radio.if_chain();
    assert!(gate.squelch_ready() && !gate.squelch_open());
}

/// A bookmark recall sends the mode and then the squelch.
#[test]
fn a_squelch_sent_after_the_mode_gates_only_where_the_mode_allows_it() {
    for (mode, gates) in [(DemodMode::Cw, false), (DemodMode::Nfm, true)] {
        for squelch in [
            UiToDsp::SetSquelchEnabled(true),
            UiToDsp::SetAutoSquelch(true),
        ] {
            let label = format!("{squelch:?} in {mode:?}");
            let (mut state, tx, _rx) = stopped();
            handle_command(&mut state, &tx, UiToDsp::SetDemodMode(mode));
            handle_command(&mut state, &tx, squelch);
            assert_eq!(state.radio.if_chain().squelch_active(), gates, "{label}");
        }
    }
}
