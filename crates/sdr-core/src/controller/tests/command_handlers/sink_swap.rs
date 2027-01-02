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
    assert!(!state.sink.offline);
}

#[test]
fn sink_swap_while_running_success_emits_active_and_clears_latch() {
    let (dsp_tx, rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    state.running = true;
    state.sink.offline = true; // stale latch from a prior failure
    "127.0.0.1".clone_into(&mut state.sink.network_host);
    state.sink.network_port = 0; // ephemeral bind always succeeds
    state.sink.network_protocol = sdr_types::Protocol::TcpClient;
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
        !state.sink.offline,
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
    "127.0.0.1".clone_into(&mut state.sink.network_host);
    state.sink.network_port = port;
    state.sink.network_protocol = sdr_types::Protocol::TcpClient;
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
        state.sink.offline,
        "failed start must latch the write path off"
    );
    drop(blocker);
}

/// What stands before the host can be a name and a password (#1261).
#[test]
fn the_network_sinks_address_is_logged_without_credentials() {
    let (tx, _rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    let command = UiToDsp::SetNetworkSinkConfig {
        hostname: "jo:p@ss@radio.local".into(),
        port: 7355,
        protocol: sdr_types::Protocol::Udp,
    };
    let run = || handle_command(&mut state, &tx, command);
    let ((), lines) = sdr_types::log_capture::capture("debug", run);
    let host = lines.iter().find_map(|line| line.field("hostname"));
    assert_eq!(host, Some("radio.local"));
    assert!(!format!("{lines:?}").contains("p@ss"), "{lines:?}");
    // It is still used as it was typed.
    assert_eq!(state.sink.network_host, "jo:p@ss@radio.local");
}
