//! What the user is told, and what keeps running, when the Airspy refuses a
//! frequency it cannot reach (#1098). The refusal itself is the adapter's.
use super::*;
use crate::messages::TuneRejection;
use sdr_types::{OutOfTunerRange, SourceError};

const PLAYING_HZ: f64 = 100_000_000.0;
const SHORTWAVE_HZ: f64 = 8_080_000.0;
const REFUSAL: &str = "8.080 MHz is below this Airspy's 24 MHz limit. \
                       Enter the Upconverter Offset if an upconverter is fitted.";

fn below_the_range() -> OutOfTunerRange {
    OutOfTunerRange {
        receiver: "Airspy",
        display_hz: SHORTWAVE_HZ,
        converter_offset_hz: 0.0,
        range: 24_000_000..1_900_000_000,
    }
}

/// An Airspy with no converter, playing, that is asked for shortwave.
fn airspy_without_a_converter() -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (mut state, tx, rx) = playing();
    state.source_type = SourceType::Airspy;
    state.center_freq = PLAYING_HZ;
    state.source = Some(Box::new(RecordingSource {
        tune_refusal: Some(below_the_range()),
        ..Default::default()
    }));
    (state, tx, rx)
}

fn assert_still_playing(state: &DspState, events: &[DspToUi]) {
    assert!(state.running && state.source.is_some());
    assert_eq!(state.center_freq.to_bits(), PLAYING_HZ.to_bits());
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, DspToUi::SourceStopped(_))),
        "{events:?}"
    );
}

/// A manual tune and continuous WEFAX auto-catch both send `Tune`.
#[test]
fn a_tune_below_the_range_is_rejected_with_the_limit_and_playback_continues() {
    let (mut state, tx, rx) = airspy_without_a_converter();
    handle_command(&mut state, &tx, tune_request(SHORTWAVE_HZ));
    let events = drain(&rx);
    assert_tune_reply(
        &events,
        Err(TuneRejection {
            requested_hz: SHORTWAVE_HZ,
            center_hz: PLAYING_HZ,
            vfo_hz: 0.0,
        }),
    );
    let told = format!("Tune failed: {REFUSAL}");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, DspToUi::Error(text) if *text == told)),
        "{events:?}"
    );
    assert_still_playing(&state, &events);
}

#[test]
fn wefax_scan_now_fails_with_the_limit_and_playback_continues() {
    let (mut state, tx, rx) = airspy_without_a_converter();
    let scan = UiToDsp::TryWefaxTune {
        id: 7,
        freq_hz: 8_080_000,
    };
    handle_command(&mut state, &tx, scan);
    let events = drain(&rx);
    assert!(
        events.iter().any(|event| matches!(
            event,
            DspToUi::WefaxTuneResult { id: 7, result: Err(text), told: false } if text == REFUSAL
        )),
        "{events:?}"
    );
    assert_still_playing(&state, &events);
}

/// The adapter refuses before it opens the receiver, so antenna power is
/// as it was. The user is told so, as for an offset refused before Play.
/// Only the Airspy makes that promise.
#[test]
fn play_on_an_untunable_frequency_says_that_the_airspy_stayed_closed() {
    for (receiver, told) in [
        (
            SourceType::Airspy,
            format!("Airspy stayed closed. Bias-T unchanged. {REFUSAL}"),
        ),
        (SourceType::RtlSdr, REFUSAL.to_owned()),
    ] {
        let (tx, _rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        state.source_type = receiver;
        let mut source = RecordingSource {
            start_error: Some(SourceError::OutOfTunerRange(below_the_range())),
            ..Default::default()
        };
        let error = source::start_configured_source(&mut state, &mut source, &tx).unwrap_err();
        assert_eq!(error, told);
    }
}
