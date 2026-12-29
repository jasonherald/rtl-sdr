use super::*;

// ─── start_swapped_sink lifecycle ───

fn network_statuses(rx: &mpsc::Receiver<DspToUi>) -> Vec<NetworkSinkStatus> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let DspToUi::NetworkSinkStatus(s) = ev {
            out.push(s);
        }
    }
    out
}

#[test]
fn sink_swap_while_stopped_emits_inactive_only() {
    let (dsp_tx, rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    assert!(!state.running);
    handle_command(
        &mut state,
        &dsp_tx,
        UiToDsp::SetAudioSinkType(AudioSinkType::Network),
    );
    // Nothing is on the wire yet — the panel must not misreport a
    // not-yet-bound sink as Active.
    assert_eq!(network_statuses(&rx), vec![NetworkSinkStatus::Inactive]);
    assert!(!state.audio_sink_offline);
}

#[test]
fn sink_swap_while_running_success_emits_active_and_clears_latch() {
    let (dsp_tx, rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    state.running = true;
    state.audio_sink_offline = true; // stale latch from a prior failure
    "127.0.0.1".clone_into(&mut state.network_sink_host);
    state.network_sink_port = 0; // ephemeral bind always succeeds
    state.network_sink_protocol = sdr_types::Protocol::TcpClient;
    handle_command(
        &mut state,
        &dsp_tx,
        UiToDsp::SetAudioSinkType(AudioSinkType::Network),
    );
    let statuses = network_statuses(&rx);
    assert!(
        matches!(&statuses[..], [NetworkSinkStatus::Active { .. }]),
        "{statuses:?}"
    );
    assert!(
        !state.audio_sink_offline,
        "successful start must clear the offline latch"
    );
}

#[test]
fn sink_swap_while_running_failure_latches_offline_and_emits_error() {
    // Occupy a port so the sink's TCP listener bind fails
    // deterministically.
    let blocker = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = blocker.local_addr().unwrap().port();

    let (dsp_tx, rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    state.running = true;
    "127.0.0.1".clone_into(&mut state.network_sink_host);
    state.network_sink_port = port;
    state.network_sink_protocol = sdr_types::Protocol::TcpClient;
    handle_command(
        &mut state,
        &dsp_tx,
        UiToDsp::SetAudioSinkType(AudioSinkType::Network),
    );
    let statuses = network_statuses(&rx);
    assert!(
        matches!(&statuses[..], [NetworkSinkStatus::Error { .. }]),
        "{statuses:?}"
    );
    assert!(
        state.audio_sink_offline,
        "failed start must latch the write path off"
    );
    drop(blocker);
}
