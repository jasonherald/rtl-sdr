//! Every manual tune answers once, before its ordered VFO echo (#1083).
use super::*;
use crate::messages::TuneRejection;

fn reject(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    rx: &mpsc::Receiver<DspToUi>,
    requested_hz: f64,
) -> Vec<DspToUi> {
    let held = TuneRejection {
        requested_hz,
        center_hz: state.center_freq,
        vfo_hz: state.channel.vfo_offset,
    };
    handle_command(state, tx, tune_request(requested_hz));
    let events = drain(rx);
    assert_tune_reply(&events, Err(held));
    assert_eq!(state.center_freq.to_bits(), held.center_hz.to_bits());
    assert_eq!(state.channel.vfo_offset.to_bits(), held.vfo_hz.to_bits());
    events
}

#[test]
fn failed_rtl_tune_restores_and_reports_the_previous_center() {
    for fail_restore in [false, true] {
        let (tx, rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        state.source_type = SourceType::RtlSdr;
        state.center_freq = 100_000_000.0;
        state.channel.vfo_offset = 500.0;
        state.running = true;
        let source = RecordingSource {
            reject_tune: true,
            fail_restore,
            ..Default::default()
        };
        let live = source.live_tunes.clone();
        state.source = Some(Box::new(source));
        let events = reject(&mut state, &tx, &rx, 7_000_000.0);
        assert_eq!(*live.lock().unwrap(), [7_000_000.0]);
        assert_eq!(state.running, !fail_restore);
        assert_eq!(state.source.is_some(), !fail_restore);
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, DspToUi::SourceStopped(_)))
                .count(),
            usize::from(fail_restore)
        );
    }
}

#[test]
fn rtl_tcp_accepts_a_queued_tune_but_refuses_an_invalid_converter_sum() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::RtlTcp;
    state.running = true;
    // No connection. A valid tune is cached for the next handshake.
    state.source = Some(Box::new(sdr_source_network::RtlTcpSource::new(
        "127.0.0.1",
        1234,
    )));
    handle_command(&mut state, &tx, UiToDsp::SetConverterOffset(120_000_000.0));
    handle_command(&mut state, &tx, tune_request(7_000_000.0));
    assert_tune_reply(&drain(&rx), Ok(()));
    assert_eq!(state.center_freq.to_bits(), 7_000_000.0_f64.to_bits());
    state.channel.vfo_offset = -1_250.0;
    reject(&mut state, &tx, &rx, 4_200_000_000.0);
    assert!(state.running);
}

#[test]
fn rejected_tunes_leave_wefax_intact_and_airband_lock_prevents_a_write() {
    for device in [SourceType::RtlSdr, SourceType::RtlTcp] {
        let (mut state, tx, rx) = wefax_chart_in_progress();
        state.source_type = device;
        let source = RecordingSource {
            reject_tune: true,
            ..Default::default()
        };
        let tunes = source.tunes.clone();
        state.source = Some(Box::new(source));
        state.channel.vfo_offset = -850.0;
        reject(&mut state, &tx, &rx, 6_340_500.0);
        assert_wefax_chart(&state, true);
        state.acars.pre_lock = Some(test_pre_lock_snapshot());
        reject(&mut state, &tx, &rx, 7_000_000.0);
        assert_eq!(*tunes.lock().unwrap(), [6_340_500.0]);
    }
}

#[test]
fn label_only_inputs_and_stopped_receivers_do_not_require_live_tuning() {
    for device in [SourceType::File, SourceType::Network, SourceType::RtlSdr] {
        let (tx, rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        state.source_type = device;
        state.running = device != SourceType::RtlSdr;
        let source = RecordingSource::default();
        let live = source.live_tunes.clone();
        state.source = Some(Box::new(source));
        handle_command(&mut state, &tx, tune_request(107_000_000.0));
        assert_tune_reply(&drain(&rx), Ok(()));
        assert_eq!(state.center_freq.to_bits(), 107_000_000.0_f64.to_bits());
        assert_eq!(live.lock().unwrap().len(), 0);
    }
}
