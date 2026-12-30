use super::*;

#[cfg(target_os = "linux")]
#[test]
fn stopped_local_sink_reports_once_and_mutes_further_writes() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).expect("controller");
    state.bufs.audio.push(sdr_types::Stereo::default());
    // Unstarted PipeWire sinks return NotRunning without opening a device.
    play(&mut state, &tx, 1);
    assert!(state.sink.offline);
    assert!(matches!(rx.try_recv(), Ok(DspToUi::Error(_))));
    play(&mut state, &tx, 1);
    assert!(rx.try_recv().is_err());
}

#[test]
fn network_sink_survives_transient_error_and_stops_once_on_disconnect() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).expect("controller");
    state.sink.slot = AudioSinkSlot::network("127.0.0.1", 0, Protocol::TcpClient);
    state.sink.kind = AudioSinkType::Network;
    state
        .sink
        .slot
        .start()
        .expect("ephemeral loopback listener");
    state.bufs.audio.push(sdr_types::Stereo::default());

    handle_sink_error(
        &mut state,
        &tx,
        &SinkError::Io(std::io::ErrorKind::WouldBlock.into()),
    );
    play(&mut state, &tx, 1);
    assert!(!state.sink.offline);
    assert!(rx.try_recv().is_err());

    handle_sink_error(&mut state, &tx, &SinkError::Disconnected);
    assert!(state.sink.offline);
    assert!(matches!(
        state.sink.slot.write_samples(&state.bufs.audio),
        Err(SinkError::NotRunning)
    ));
    assert!(matches!(
        rx.try_recv(),
        Ok(DspToUi::NetworkSinkStatus(NetworkSinkStatus::Error { .. }))
    ));
    play(&mut state, &tx, 1);
    assert!(rx.try_recv().is_err());
}
