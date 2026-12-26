use super::*;
use crate::messages::{AgcType, AirspyGain, GainEdit, GainEditId, GainOutcome};
use sdr_types::SourceError;

fn request(id: u64, edit: GainEdit) -> UiToDsp {
    UiToDsp::SetAirspyGain {
        id: GainEditId(id),
        edit,
    }
}

fn setup() -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_factory = Some(|_| Box::new(RecordingSource::default()));
    state.audio_sink = AudioSinkSlot::network("127.0.0.1", 0, sdr_types::Protocol::TcpClient);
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
    assert_eq!(*source.gain_modes.lock().unwrap(), [true, false, true]);
    assert_eq!(*source.gains.lock().unwrap(), [0, 149, 210]);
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
        gain_error: Some(SourceError::InvalidParameter("USB stall, restored".into())),
        ..Default::default()
    };
    let modes = source.gain_modes.clone();
    let gains = source.gains.clone();
    state.source = Some(Box::new(source));
    state.running = true;
    let hardware = GainEdit::Agc(AgcType::Hardware);
    handle_command(&mut state, &tx, request(1, hardware));
    assert!(state.running);
    assert!(!state.gain.edited);
    assert!(state.radio.if_chain().software_agc_enabled());
    handle_command(&mut state, &tx, request(2, GainEdit::Step(0)));
    assert!(state.radio.if_chain().software_agc_enabled());
    handle_command(&mut state, &tx, request(3, hardware));
    assert!(!state.radio.if_chain().software_agc_enabled());
    assert_eq!(*modes.lock().unwrap(), [false, true, false]);
    assert_eq!(*gains.lock().unwrap(), [140, 0, 0]);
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
    assert!(!state.gain.edited);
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
    state.tuner_gain_index = Some(4);
    state.tuner_gain_tenths_db = 149;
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
    assert_eq!(state.tuner_gain_index, Some(4));
    assert_eq!(state.tuner_gain_tenths_db, 149);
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
