//! Software AGC leaves the tuner in manual gain, so a gain edit made while it
//! is on has to reach the tuner (#1100).

use super::*;
use crate::messages::{AgcType, AirspyGain, GainEdit, GainEditId, GainOutcome};

struct Live {
    state: DspState,
    tx: mpsc::Sender<DspToUi>,
    rx: mpsc::Receiver<DspToUi>,
    /// The gain calls that reached the tuner.
    calls: GainCalls,
}

/// A running receiver of this type with Software AGC selected.
fn live(source_type: SourceType) -> Live {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    handle_command(&mut state, &tx, select_source(1, source_type));
    let airspy = AirspyGain {
        step: 14,
        agc: AgcType::Software,
    };
    let restore = UiToDsp::RestoreTunerGains {
        rtl_db: 14.9,
        rtl_agc: AgcType::Software,
        airspy,
    };
    handle_command(&mut state, &tx, restore);
    let source = RecordingSource::default();
    let calls = source.gain_calls();
    state.source = Some(Box::new(source));
    state.running = true;
    assert!(state.radio.if_chain().software_agc_enabled());
    Live {
        state,
        tx,
        rx,
        calls,
    }
}

#[test]
fn an_airspy_step_edit_under_software_agc_reaches_the_live_tuner() {
    let mut live = live(SourceType::Airspy);
    let edit = UiToDsp::SetAirspyGain {
        id: GainEditId(1),
        edit: GainEdit::Step(9),
    };
    handle_command(&mut live.state, &live.tx, edit);
    let accepted = AirspyGain {
        step: 9,
        agc: AgcType::Software,
    };
    let replies: Vec<_> = live
        .rx
        .try_iter()
        .filter_map(|event| match event {
            DspToUi::AirspyGainResult { id, gain, outcome } => Some((id.0, gain, outcome)),
            _ => None,
        })
        .collect();
    assert_eq!(replies, [(1, accepted, GainOutcome::Accepted)]);
    assert_eq!(live.calls.profiles(), [(true, 90)]);
    assert_eq!(live.calls.separate(), (vec![], vec![]));
    assert!(live.state.radio.if_chain().software_agc_enabled());
}

#[test]
fn an_rtl_gain_edit_under_software_agc_reaches_the_live_tuner() {
    let mut live = live(SourceType::RtlSdr);
    handle_command(&mut live.state, &live.tx, UiToDsp::SetGain(30.0));
    assert_eq!(live.calls.separate(), (vec![], vec![300]));
    assert_eq!(live.calls.profiles(), []);
    assert_eq!(live.state.rtl.tuner_gain_tenths_db, 300);
    assert!(live.state.radio.if_chain().software_agc_enabled());
    assert!(
        !live
            .rx
            .try_iter()
            .any(|event| matches!(event, DspToUi::Error(_)))
    );
}
