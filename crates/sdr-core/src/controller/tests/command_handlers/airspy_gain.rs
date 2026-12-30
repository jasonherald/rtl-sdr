use super::*;
use crate::messages::{AgcType, AirspyGain, GainEdit, GainEditId, GainOutcome};
use sdr_types::SourceError;

fn request(id: u64, edit: GainEdit) -> UiToDsp {
    UiToDsp::SetAirspyGain {
        id: GainEditId(id),
        edit,
    }
}

/// A refused edit whose previous gain is in force again.
fn restored(cause: &str) -> SourceError {
    SourceError::Gain {
        state: sdr_types::GainState::Restored,
        cause: cause.into(),
    }
}

fn setup() -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_factory = Some(|_| Box::new(RecordingSource::default()));
    state.sink.slot = AudioSinkSlot::network("127.0.0.1", 0, sdr_types::Protocol::TcpClient);
    handle_command(&mut state, &tx, select_source(1, SourceType::Airspy));
    (state, tx, rx)
}

fn replies(rx: &mpsc::Receiver<DspToUi>) -> Vec<(u64, AirspyGain, GainOutcome)> {
    rx.try_iter()
        .filter_map(|event| match event {
            DspToUi::AirspyGainResult { id, gain, outcome } => Some((id.0, gain, outcome)),
            _ => None,
        })
        .collect()
}

#[test]
fn live_switches_replay_separate_agc_and_gain_preferences() {
    let (mut state, tx, rx) = setup();
    let airspy = AirspyGain {
        step: 0,
        agc: AgcType::Software,
    };
    handle_command(
        &mut state,
        &tx,
        UiToDsp::RestoreTunerGains {
            rtl_db: 14.9,
            rtl_agc: AgcType::Hardware,
            airspy,
        },
    );
    handle_command(&mut state, &tx, UiToDsp::Start);
    assert!(state.running);
    assert!(state.radio.if_chain().software_agc_enabled());
    let mut source = RecordingSource::default();
    source::airspy_pre_start_settings(&state, &mut source).unwrap();
    handle_command(&mut state, &tx, request(1, GainEdit::Step(21)));
    handle_command(&mut state, &tx, select_source(2, SourceType::RtlSdr));
    assert!(state.running);
    assert!(!state.radio.if_chain().software_agc_enabled());
    source::rtl_sdr_pre_start_settings(&state, &mut source);
    handle_command(&mut state, &tx, select_source(3, SourceType::Airspy));
    assert!(state.running);
    assert!(state.radio.if_chain().software_agc_enabled());
    source::airspy_pre_start_settings(&state, &mut source).unwrap();
    // Each Airspy replay is one edit. The RTL-SDR takes its mode and its
    // gain in two calls.
    let calls = source.gain_calls();
    assert_eq!(calls.profiles(), [(true, 0), (true, 210)]);
    assert_eq!(calls.separate(), (vec![false], vec![149]));
    assert_eq!(
        replies(&rx),
        [(1, AirspyGain { step: 21, ..airspy }, GainOutcome::Accepted)]
    );
    handle_command(&mut state, &tx, UiToDsp::Stop);
}

#[test]
fn rejected_hardware_agc_keeps_software_agc_and_retries_the_complete_profile() {
    let (mut state, tx, rx) = setup();
    let source = RecordingSource {
        gain_error: Some(restored("USB stall")),
        ..Default::default()
    };
    let calls = source.gain_calls();
    state.source = Some(Box::new(source));
    state.running = true;
    let hardware = GainEdit::Agc(AgcType::Hardware);
    handle_command(&mut state, &tx, request(1, hardware));
    assert!(state.running);
    assert!(state.gain.last_accepted.is_none());
    assert!(state.radio.if_chain().software_agc_enabled());
    handle_command(&mut state, &tx, request(2, GainEdit::Step(0)));
    assert!(state.radio.if_chain().software_agc_enabled());
    handle_command(&mut state, &tx, request(3, hardware));
    assert!(!state.radio.if_chain().software_agc_enabled());
    assert_eq!(calls.profiles(), [(false, 140), (true, 0), (false, 0)]);
    assert_eq!(calls.separate(), (vec![], vec![]));
    let prev = AirspyGain::default();
    let zero = AirspyGain { step: 0, ..prev };
    let auto = AirspyGain {
        agc: AgcType::Hardware,
        ..zero
    };
    assert_eq!(
        replies(&rx),
        [
            (1, prev, GainOutcome::Rejected),
            (2, zero, GainOutcome::Accepted),
            (3, auto, GainOutcome::Accepted),
        ]
    );
}

#[test]
fn failed_restore_stops_once_and_rejects_queued_edits_until_reopen() {
    let (mut state, tx, rx) = setup();
    state.source = Some(Box::new(RecordingSource {
        gain_error: Some(SourceError::GainRestoreFailed {
            change: "USB stalled".into(),
            restore: "unplugged".into(),
        }),
        ..Default::default()
    }));
    state.running = true;
    for id in 1..=2 {
        handle_command(&mut state, &tx, request(id, GainEdit::Step(0)));
    }
    assert!(!state.running);
    assert!(state.source.is_none());
    assert!(state.gain.last_accepted.is_none());
    assert_recovery_events(&drain(&rx));
    handle_command(&mut state, &tx, UiToDsp::Start);
    assert!(state.running);
    assert_eq!(state.gain.airspy, AirspyGain::default());
    handle_command(&mut state, &tx, request(3, GainEdit::Step(0)));
    assert_eq!(
        replies(&rx),
        [(
            3,
            AirspyGain {
                step: 0,
                ..Default::default()
            },
            GainOutcome::Accepted
        )]
    );
    handle_command(&mut state, &tx, UiToDsp::Stop);
}

#[test]
fn invalid_steps_and_legacy_commands_do_not_overwrite_rtl_preferences() {
    let (mut state, tx, rx) = setup();
    state.rtl.tuner_gain_index = Some(4);
    state.rtl.tuner_gain_tenths_db = 149;
    handle_command(&mut state, &tx, UiToDsp::SetGainByIndex(21));
    handle_command(&mut state, &tx, UiToDsp::SetGain(14.9));
    handle_command(&mut state, &tx, request(1, GainEdit::Step(22)));
    assert_eq!(state.gain.airspy.step, 21);
    assert_eq!(
        replies(&rx),
        [(1, state.gain.airspy, GainOutcome::Rejected)]
    );
    handle_command(&mut state, &tx, UiToDsp::SetGain(0.0));
    assert_eq!(state.gain.airspy.step, 0);
    assert_eq!(state.rtl.tuner_gain_index, Some(4));
    assert_eq!(state.rtl.tuner_gain_tenths_db, 149);
}

fn assert_recovery_events(events: &[DspToUi]) {
    let mut stops = 0;
    let mut recovery = Vec::new();
    let mut warning = false;
    for event in events {
        match event {
            DspToUi::SourceStopped(_) => stops += 1,
            DspToUi::Error(error) if error.contains("Press Play") => warning = true,
            DspToUi::AirspyGainResult { id, gain, outcome } => {
                assert_eq!(*gain, AirspyGain::default());
                assert_eq!(*outcome, GainOutcome::ReopenRequired);
                recovery.push(id.0);
            }
            _ => {}
        }
    }
    assert_eq!(stops, 1);
    assert!(warning);
    assert_eq!(recovery, [1, 2]);
}

#[test]
fn independent_agc_commands_can_enable_both_until_the_panel_selects_one() {
    let (mut state, tx, rx) = setup();
    let source = RecordingSource::default();
    let calls = source.gain_calls();
    state.running = true;
    state.source = Some(Box::new(source));
    handle_command(&mut state, &tx, UiToDsp::SetSoftwareAgc(false));
    handle_command(&mut state, &tx, UiToDsp::SetAgc(true));
    assert!(!state.radio.if_chain().software_agc_enabled());
    handle_command(&mut state, &tx, UiToDsp::SetSoftwareAgc(true));
    assert!(state.radio.if_chain().software_agc_enabled());
    assert_eq!(state.gain.airspy.agc, AgcType::Hardware);
    assert_eq!(calls.profiles(), [(false, 140)]);
    handle_command(&mut state, &tx, UiToDsp::SetAgc(false));
    assert!(state.radio.if_chain().software_agc_enabled());
    assert_eq!(state.gain.airspy.agc, AgcType::Software);
    handle_command(&mut state, &tx, UiToDsp::SetAgc(true));
    handle_command(&mut state, &tx, UiToDsp::SetGainByIndex(9));
    assert!(state.radio.if_chain().software_agc_enabled());
    assert_eq!(
        calls.profiles(),
        [(false, 140), (true, 140), (false, 140), (false, 90)]
    );
    assert_eq!(calls.separate(), (vec![], vec![]));
    handle_command(
        &mut state,
        &tx,
        request(1, GainEdit::Agc(AgcType::Hardware)),
    );
    assert!(!state.radio.if_chain().software_agc_enabled());
    assert_eq!(
        replies(&rx),
        [(1, state.gain.airspy, GainOutcome::Accepted)]
    );
}

#[test]
fn restore_seeds_a_closed_controller_but_never_replaces_a_retained_or_live_source() {
    let (mut state, tx, _rx) = setup();
    let saved = AirspyGain {
        step: 7,
        agc: AgcType::Hardware,
    };
    handle_command(
        &mut state,
        &tx,
        UiToDsp::RestoreTunerGains {
            rtl_db: 14.9,
            rtl_agc: AgcType::Hardware,
            airspy: saved,
        },
    );
    assert_eq!(state.gain.airspy, saved);
    assert!(!state.radio.if_chain().software_agc_enabled());
    let source = RecordingSource::default();
    let calls = source.gain_calls();
    state.source = Some(Box::new(source));
    for running in [false, true] {
        state.running = running;
        handle_command(
            &mut state,
            &tx,
            UiToDsp::RestoreTunerGains {
                rtl_db: 3.4,
                rtl_agc: AgcType::Off,
                airspy: AirspyGain::default(),
            },
        );
        assert_eq!(state.gain.airspy, saved);
        assert!(!state.radio.if_chain().software_agc_enabled());
        assert!(state.rtl.tuner_agc_auto);
        assert_eq!(state.rtl.tuner_gain_tenths_db, 149);
    }
    assert_eq!(calls.profiles(), []);
    assert_eq!(calls.separate(), (vec![], vec![]));
}

#[test]
fn idle_edits_seed_play_but_stopped_handles_and_wrong_sources_reject_them() {
    let (mut state, tx, rx) = setup();
    handle_command(&mut state, &tx, request(1, GainEdit::Step(9)));
    let saved = AirspyGain {
        step: 9,
        ..Default::default()
    };
    let mut source = RecordingSource::default();
    source::airspy_pre_start_settings(&state, &mut source).unwrap();
    let calls = source.gain_calls();
    state.source = Some(Box::new(source));
    handle_command(&mut state, &tx, request(2, GainEdit::Step(7)));
    state.source_type = SourceType::RtlSdr;
    state.running = true;
    handle_command(
        &mut state,
        &tx,
        request(3, GainEdit::Agc(AgcType::Hardware)),
    );
    assert_eq!(
        replies(&rx),
        [
            (1, saved, GainOutcome::Accepted),
            (2, saved, GainOutcome::Rejected),
            (3, saved, GainOutcome::Rejected),
        ]
    );
    assert_eq!(calls.profiles(), [(true, 90)]);
    assert_eq!(calls.separate(), (vec![], vec![]));
    assert_eq!(state.gain.airspy, saved);
    assert!(!state.rtl.tuner_agc_auto);
}

#[test]
fn recalled_profile_is_validated_and_applied_as_a_single_edit() {
    let (mut state, tx, rx) = setup();
    let source = RecordingSource {
        gain_error: Some(restored("USB stall")),
        ..Default::default()
    };
    let calls = source.gain_calls();
    state.source = Some(Box::new(source));
    state.running = true;
    let saved = AirspyGain {
        step: 21,
        agc: AgcType::Hardware,
    };
    for (id, step) in [(1, 22), (2, 21), (3, 21)] {
        handle_command(
            &mut state,
            &tx,
            request(id, GainEdit::Profile(AirspyGain { step, ..saved })),
        );
    }
    let original = AirspyGain::default();
    assert_eq!(
        replies(&rx),
        [
            (1, original, GainOutcome::Rejected),
            (2, original, GainOutcome::Rejected),
            (3, saved, GainOutcome::Accepted)
        ]
    );
    // Step 22 is refused before it reaches the receiver. Each of the two
    // others is one edit of mode and gain together.
    assert_eq!(calls.profiles(), [(false, 210), (false, 210)]);
    assert_eq!(calls.separate(), (vec![], vec![]));
}
