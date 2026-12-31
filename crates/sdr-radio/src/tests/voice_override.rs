//! The caller's voice squelch under the setting of a scanned channel.
use super::*;
use sdr_dsp::voice_squelch::VoiceSquelchMode::{self, Off, Snr, Syllabic};

const USERS: VoiceSquelchMode = Syllabic { threshold: 0.2 };
const CHANNELS: VoiceSquelchMode = Snr { threshold_db: 9.0 };

fn nfm(users: VoiceSquelchMode, channel: VoiceSquelchMode) -> RadioModule {
    let mut radio = RadioModule::with_default_rate().unwrap();
    radio.set_mode(DemodMode::Nfm).unwrap();
    radio.set_voice_squelch_mode(users).unwrap();
    radio.set_voice_squelch_override(Some(channel)).unwrap();
    assert_settings(&radio, channel, users);
    assert_eq!(radio.voice_squelch_override(), Some(channel));
    radio
}

/// `in_force` gates the audio, and `users` is what the caller set.
fn assert_settings(radio: &RadioModule, in_force: VoiceSquelchMode, users: VoiceSquelchMode) {
    assert_eq!(radio.voice_squelch_mode(), in_force);
    assert_eq!(radio.af_chain().voice_squelch_mode(), in_force);
    assert_eq!(radio.voice_squelch_preference(), users);
}

#[test]
fn both_settings_come_back_after_a_mode_without_voice_squelch() {
    for mode in [DemodMode::Wfm, DemodMode::Am] {
        let mut radio = nfm(USERS, CHANNELS);
        radio.set_mode(mode).unwrap();
        assert_eq!(radio.af_chain().voice_squelch_mode(), Off);
        radio.set_mode(DemodMode::Nfm).unwrap();
        assert_settings(&radio, CHANNELS, USERS);
        radio.clear_voice_squelch_override();
        assert_settings(&radio, USERS, USERS);
    }
}

#[test]
fn an_override_set_or_cleared_outside_nfm_never_gates_there() {
    let mut radio = nfm(USERS, Off);
    radio.set_mode(DemodMode::Wfm).unwrap();
    radio.set_voice_squelch_override(Some(CHANNELS)).unwrap();
    assert_eq!(radio.af_chain().voice_squelch_mode(), Off);
    radio.set_voice_squelch_override(None).unwrap();
    assert_eq!(radio.af_chain().voice_squelch_mode(), Off);
    radio.set_mode(DemodMode::Nfm).unwrap();
    assert_settings(&radio, USERS, USERS);
}

#[test]
fn a_channel_with_an_invalid_voice_squelch_leaves_the_users_in_force() {
    let mut radio = nfm(USERS, CHANNELS);
    let invalid = Snr {
        threshold_db: f32::NAN,
    };
    assert!(radio.set_voice_squelch_override(Some(invalid)).is_err());
    assert_settings(&radio, USERS, USERS);
    assert_eq!(radio.voice_squelch_override(), None);
}

#[test]
fn a_refused_edit_keeps_the_override_and_the_users_setting() {
    let mut radio = nfm(USERS, CHANNELS);
    assert!(radio.set_voice_squelch_threshold(f32::NAN).is_err());
    assert_settings(&radio, CHANNELS, USERS);
    let invalid = Syllabic { threshold: -1.0 };
    assert!(radio.set_voice_squelch_mode(invalid).is_err());
    assert_settings(&radio, CHANNELS, USERS);
}

/// Play a steady tone in the voice band until the SNR gate opens.
fn open_the_gate(radio: &mut RadioModule) {
    /// About 1 kHz at the 50 kHz of NFM audio.
    const CYCLE_SAMPLES: u16 = 48;
    /// About a second of the tone, well past the time the gate takes to open.
    const CYCLES: usize = 1_000;
    let tone: Vec<_> = (0..CYCLE_SAMPLES)
        .map(|n| std::f32::consts::TAU * f32::from(n) / f32::from(CYCLE_SAMPLES))
        .map(|phase| Stereo::mono(phase.sin()))
        .collect::<Vec<_>>()
        .repeat(CYCLES);
    let mut output = vec![Stereo::default(); radio.max_output_samples(tone.len())];
    radio.af_chain_mut().process(&tone, &mut output).unwrap();
    assert!(radio.voice_squelch_open());
}

type Edit = fn(&mut RadioModule) -> Result<(), RadioError>;

#[test]
fn a_new_threshold_leaves_the_detector_running_and_a_new_kind_replaces_it() {
    let retuned = Snr { threshold_db: 8.0 };
    let edits: [Edit; 2] = [
        |radio| radio.set_voice_squelch_mode(Snr { threshold_db: 8.0 }),
        |radio| radio.set_voice_squelch_threshold(8.0),
    ];
    for edit in edits {
        // The channel's own setting, and then the caller's.
        let mut radio = nfm(USERS, CHANNELS);
        open_the_gate(&mut radio);
        edit(&mut radio).unwrap();
        assert_settings(&radio, retuned, retuned);
        assert!(radio.voice_squelch_open(), "still in the call");
        edit(&mut radio).unwrap();
        assert!(radio.voice_squelch_open(), "still in the call");

        radio.set_voice_squelch_mode(USERS).unwrap();
        assert_settings(&radio, USERS, USERS);
        assert!(!radio.voice_squelch_open(), "a new detector starts closed");
    }
}
