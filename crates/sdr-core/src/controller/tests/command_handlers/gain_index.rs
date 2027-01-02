use super::*;

// Coverage for the #816 PR B command handlers CodeRabbit flagged as
// untested: the gain-index bounds fallback (which must not dispatch
// out-of-range indices to remote rtl_tcp servers) and the audio-sink
// swap lifecycle in `start_swapped_sink` (offline latch + status
// events).

/// Fake source for the gain-index bounds check: a configurable local
/// gain table, an optional `rtl_tcp` `Connected.gain_count`, and a
/// `set_gain_by_index` that always errors — so a `"Set gain failed"`
/// event is positive proof the command was dispatched to the source,
/// distinguishable from the `"out of range"` rejection that must
/// short-circuit before dispatch.
struct FakeGainSource {
    gains: Vec<i32>,
    rtl_tcp_gain_count: Option<u32>,
}

impl Source for FakeGainSource {
    fn name(&self) -> &'static str {
        "fake-gain"
    }
    fn start(&mut self) -> Result<(), sdr_types::SourceError> {
        Ok(())
    }
    fn stop(&mut self) -> Result<(), sdr_types::SourceError> {
        Ok(())
    }
    fn tune(&mut self, _frequency_hz: f64) -> Result<(), sdr_types::SourceError> {
        Ok(())
    }
    fn sample_rates(&self) -> &[f64] {
        &[2_400_000.0]
    }
    fn sample_rate(&self) -> f64 {
        2_400_000.0
    }
    fn set_sample_rate(&mut self, _rate: f64) -> Result<(), sdr_types::SourceError> {
        Ok(())
    }
    fn read_samples(
        &mut self,
        _output: &mut [Complex],
        _max_wait: std::time::Duration,
    ) -> Result<ReadOutcome, sdr_types::SourceError> {
        Ok(ReadOutcome::Idle)
    }
    fn gains(&self) -> &[i32] {
        &self.gains
    }
    fn set_gain_by_index(&mut self, _index: u32) -> Result<(), sdr_types::SourceError> {
        Err(sdr_types::SourceError::InvalidParameter("fake".to_string()))
    }
    fn rtl_tcp_connection_state(&self) -> Option<RtlTcpConnectionState> {
        self.rtl_tcp_gain_count
            .map(|gain_count| RtlTcpConnectionState::Connected {
                tuner_name: "R820T".to_string(),
                gain_count,
                codec: "None".to_string(),
                granted_role: None,
            })
    }
    fn set_gain_profile(
        &mut self,
        _manual: bool,
        _gain_tenths: i32,
    ) -> Result<(), sdr_types::SourceError> {
        Ok(())
    }
}

fn state_with_gain_source(
    gains: Vec<i32>,
    rtl_tcp_gain_count: Option<u32>,
) -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (dsp_tx, rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    state.source = Some(Box::new(FakeGainSource {
        gains,
        rtl_tcp_gain_count,
    }));
    (state, dsp_tx, rx)
}

#[test]
fn gain_index_rejected_by_local_table() {
    let (mut state, dsp_tx, rx) = state_with_gain_source(vec![0, 90, 496], None);
    handle_command(&mut state, &dsp_tx, UiToDsp::SetGainByIndex(3));
    let errs = error_messages(&rx);
    assert_eq!(errs.len(), 1, "expected exactly one rejection: {errs:?}");
    assert!(errs[0].contains("out of range"), "{errs:?}");
}

/// The next open must not ask for it again, and the log must not name it
/// (#1248).
#[test]
fn a_rejected_gain_index_leaves_the_stored_gain_as_it_was() {
    // The first is beyond the table. The second reaches the fake, which
    // refuses every index.
    for index in [3, 1] {
        let (mut state, dsp_tx, rx) = state_with_gain_source(vec![0, 90, 496], None);
        state.rtl.tuner_gain_index = Some(2);
        handle_command(&mut state, &dsp_tx, UiToDsp::SetGainByIndex(index));
        assert_eq!(error_messages(&rx).len(), 1);
        assert_eq!(state.rtl.tuner_gain_index, Some(2), "index {index}");
    }
}

#[test]
fn a_gain_index_sent_with_no_source_open_is_kept_for_the_next_open() {
    let (dsp_tx, _rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    handle_command(&mut state, &dsp_tx, UiToDsp::SetGainByIndex(3));
    assert_eq!(state.rtl.tuner_gain_index, Some(3));
}

#[test]
fn gain_index_falls_back_to_rtl_tcp_gain_count_for_rejection() {
    // Empty local table (rtl_tcp sources can't populate it) — the
    // Connected state's gain_count is the only source of truth.
    let (mut state, dsp_tx, rx) = state_with_gain_source(Vec::new(), Some(5));
    handle_command(&mut state, &dsp_tx, UiToDsp::SetGainByIndex(5));
    let errs = error_messages(&rx);
    assert_eq!(errs.len(), 1, "expected exactly one rejection: {errs:?}");
    assert!(
        errs[0].contains("out of range"),
        "index 5 must not be dispatched to a 5-gain server: {errs:?}"
    );
}

#[test]
fn gain_index_within_rtl_tcp_gain_count_is_dispatched() {
    let (mut state, dsp_tx, rx) = state_with_gain_source(Vec::new(), Some(5));
    handle_command(&mut state, &dsp_tx, UiToDsp::SetGainByIndex(4));
    let errs = error_messages(&rx);
    // The fake's set_gain_by_index always errors, so this message is
    // proof the in-range index reached the source.
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].contains("Set gain failed"), "{errs:?}");
}

#[test]
fn gain_index_unchecked_when_no_table_and_not_connected() {
    // Neither a local table nor a Connected rtl_tcp state: the
    // command goes through unchecked (the source may no-op or
    // surface a wire error later).
    let (mut state, dsp_tx, rx) = state_with_gain_source(Vec::new(), None);
    handle_command(&mut state, &dsp_tx, UiToDsp::SetGainByIndex(999));
    let errs = error_messages(&rx);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].contains("Set gain failed"), "{errs:?}");
}
