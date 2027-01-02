use super::*;

/// Releasing the ACARS lock retunes the receiver to where the user had
/// it, so `cleanup` has to release it while there is still a receiver
/// to retune. Released after the source is dropped, the lock would
/// clear without the hardware ever leaving the airband.
#[test]
fn cleanup_restores_the_pre_acars_tune_before_dropping_the_source() {
    let (dsp_tx, _dsp_rx) = mpsc::channel::<DspToUi>();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    let source = RecordingSource::default();
    let tunes = source.tunes.clone();
    state.source = Some(Box::new(source));
    let before_lock = test_pre_lock_snapshot();
    let restored_center_hz = before_lock.center_freq_hz;
    state.acars.pre_lock = Some(before_lock);

    cleanup(&mut state, &dsp_tx, Ended::StopCommand);

    assert!(state.source.is_none(), "cleanup drops the source");
    assert!(state.acars.pre_lock.is_none(), "cleanup releases the lock");
    assert_eq!(
        *tunes.lock().unwrap(),
        [restored_center_hz],
        "the receiver is retuned to the pre-lock center before it is dropped"
    );
}
