use super::*;

#[test]
fn idle_reads_still_publish_rtl_tcp_connection_updates() {
    let (tx, events) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.running = true;
    state.source_type = SourceType::RtlTcp;
    state.source = Some(Box::new(RecordingSource {
        rtl_tcp_status: Some(RtlTcpConnectionState::Connecting),
        ..Default::default()
    }));
    state.rtl_tcp_poll_at = std::time::Instant::now();
    let fft = SharedFftBuffer::new(state.frontend.fft_size());
    let (commands, queue) = mpsc::channel();
    let ui = std::thread::spawn(move || {
        let event = events.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(
            event,
            DspToUi::RtlTcpConnectionState(RtlTcpConnectionState::Connecting)
        ));
        commands.send(UiToDsp::Stop).unwrap();
    });
    run_controller(&mut state, &tx, &queue, &fft);
    ui.join().unwrap();
    assert!(!state.running && state.source.is_none());
}

#[test]
fn raw_network_eof_reports_one_error_and_stops() {
    let (tx, events) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.running = true;
    state.source_type = SourceType::Network;
    state.source = Some(Box::new(RecordingSource {
        next_read: Some(Err(sdr_types::SourceError::Io(
            std::io::ErrorKind::UnexpectedEof.into(),
        ))),
        ..Default::default()
    }));
    let fft = SharedFftBuffer::new(state.frontend.fft_size());
    process_iq_block(&mut state, &tx, &fft);
    assert!(!state.running && state.source.is_none());
    let events = drain(&events);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, DspToUi::Error(_)))
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, DspToUi::SourceStopped(_)))
            .count(),
        1
    );
}
