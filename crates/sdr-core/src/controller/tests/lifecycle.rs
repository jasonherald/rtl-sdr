use super::*;

#[test]
fn dsp_state_creates_successfully() {
    let (dsp_tx, _dsp_rx) = mpsc::channel::<DspToUi>();
    let state = DspState::new(dsp_tx).unwrap();
    assert!(!state.running);
    assert!(state.source.is_none());
    assert_eq!(state.bufs.iq.len(), IQ_READ_PAIRS);
    assert_eq!(state.bufs.fft.len(), DEFAULT_FFT_SIZE);
    // VFO starts as None (created on device open).
    assert!(state.channel.vfo.is_none());
    assert!((state.channel.vfo_offset - 0.0).abs() < f64::EPSILON);
}

/// A new engine points its network IQ source at this machine, on the port
/// that the network audio sink defaults to as well.
#[test]
fn a_new_engine_points_the_network_source_at_its_default_address() {
    let (dsp_tx, _dsp_rx) = mpsc::channel::<DspToUi>();
    let state = DspState::new(dsp_tx).unwrap();
    assert_eq!(state.network.host, "127.0.0.1");
    assert_eq!(state.network.port, 1234);
    assert_eq!(state.network.port, crate::DEFAULT_NETWORK_SINK_PORT);
    assert_eq!(state.network.protocol, sdr_types::Protocol::TcpClient);
}

#[test]
fn dsp_state_rtl_sdr_persist_fields_default_correctly() {
    // Pins the persist-and-reapply defaults for issue #551.
    // Each of these fields is replayed unconditionally to a
    // freshly-opened RTL-SDR source; defaults must match the
    // dongle's power-on state so first launch (no persisted
    // dispatch yet) doesn't change hardware behavior.
    let (dsp_tx, _dsp_rx) = mpsc::channel::<DspToUi>();
    let state = DspState::new(dsp_tx).unwrap();
    assert_eq!(
        state.bias.preferences,
        crate::messages::BiasPreferences::default()
    );
    assert_eq!(state.rtl.direct_sampling_mode, 0);
    assert!(!state.rtl.offset_tuning_enabled);
    assert!(!state.rtl.agc_enabled);
    assert!(!state.rtl.tuner_agc_auto);
    assert_eq!(state.rtl.tuner_gain_tenths_db, 0);
    assert!(state.rtl.tuner_gain_index.is_none());
    assert_eq!(state.rtl.ppm_correction, 0);
}

/// #693 — `DisconnectRtlTcp` must tear the session down through
/// `cleanup()` like every other stop path, so the audio sink is
/// stopped (otherwise the next Play hits `AlreadyRunning` and audio
/// is latched offline for the rest of the session).
#[test]
fn disconnect_rtl_tcp_runs_cleanup() {
    let (dsp_tx, dsp_rx) = mpsc::channel::<DspToUi>();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    state.source_type = SourceType::RtlTcp;
    state.sink.kind = AudioSinkType::Network;
    let _ = drain(&dsp_rx);
    handle_command(&mut state, &dsp_tx, UiToDsp::DisconnectRtlTcp);
    let events = drain(&dsp_rx);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DspToUi::NetworkSinkStatus(NetworkSinkStatus::Inactive))),
        "cleanup() emits NetworkSinkStatus::Inactive; got {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DspToUi::SourceStopped(_))),
        "expected SourceStopped; got {events:?}"
    );
    assert!(!state.running);
}

/// #693 — the no-source guard in `process_iq_block` (reachable after a
/// failed `rtl_tcp` rebuild) must also go through `cleanup()`.
#[test]
fn process_iq_block_without_source_runs_cleanup() {
    let (dsp_tx, dsp_rx) = mpsc::channel::<DspToUi>();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    state.sink.kind = AudioSinkType::Network;
    state.running = true;
    state.source = None;
    let fft_shared = SharedFftBuffer::new(state.frontend.fft_size());
    let _ = drain(&dsp_rx);
    process_iq_block(&mut state, &dsp_tx, &fft_shared);
    let events = drain(&dsp_rx);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DspToUi::NetworkSinkStatus(NetworkSinkStatus::Inactive))),
        "cleanup() emits NetworkSinkStatus::Inactive; got {events:?}"
    );
    assert!(!state.running);
}

/// #755 — a squelch that is not gating (manual off, auto off) reports
/// "open" permanently; that must never be presented to the scanner as
/// a carrier, or it latches in Listening on the first channel.
#[test]
fn scanner_carrier_requires_a_gating_squelch() {
    assert!(!scanner_carrier_present(false, true));
    assert!(!scanner_carrier_present(false, false));
    assert!(scanner_carrier_present(true, true));
    assert!(!scanner_carrier_present(true, false));
}

/// #755 — enabling the scanner without any squelch gating is a
/// configuration the user needs to hear about.
#[test]
fn enabling_scanner_without_squelch_warns() {
    let (dsp_tx, dsp_rx) = mpsc::channel::<DspToUi>();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    handle_command(&mut state, &dsp_tx, UiToDsp::SetSquelchEnabled(false));
    handle_command(&mut state, &dsp_tx, UiToDsp::SetAutoSquelch(false));
    let _ = drain(&dsp_rx);
    handle_command(&mut state, &dsp_tx, UiToDsp::SetScannerEnabled(true));
    let events = drain(&dsp_rx);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DspToUi::Error(m) if m.to_lowercase().contains("squelch"))),
        "expected a squelch warning, got {events:?}"
    );

    // With squelch gating there is no warning.
    handle_command(&mut state, &dsp_tx, UiToDsp::SetScannerEnabled(false));
    handle_command(&mut state, &dsp_tx, UiToDsp::SetSquelchEnabled(true));
    let _ = drain(&dsp_rx);
    handle_command(&mut state, &dsp_tx, UiToDsp::SetScannerEnabled(true));
    let events = drain(&dsp_rx);
    assert!(
        !events.iter().any(|e| matches!(e, DspToUi::Error(_))),
        "unexpected error: {events:?}"
    );
}

/// #1242 — the squelch the user has on comes back with the first channel
/// that allows it, so a receiver that sits in CW is no reason to warn.
#[test]
fn enabling_scanner_in_a_mode_without_squelch_warns_only_when_the_user_has_it_off() {
    for (manual, auto, warns) in [
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        let (dsp_tx, dsp_rx) = mpsc::channel::<DspToUi>();
        let mut state = DspState::new(dsp_tx.clone()).unwrap();
        for cmd in [
            UiToDsp::SetSquelchEnabled(manual),
            UiToDsp::SetAutoSquelch(auto),
            UiToDsp::SetDemodMode(sdr_types::DemodMode::Cw),
        ] {
            handle_command(&mut state, &dsp_tx, cmd);
        }
        let _ = drain(&dsp_rx);
        handle_command(&mut state, &dsp_tx, UiToDsp::SetScannerEnabled(true));
        let warned = drain(&dsp_rx)
            .iter()
            .any(|e| matches!(e, DspToUi::Error(text) if text.contains("squelch")));
        assert_eq!(warned, warns, "manual {manual}, auto {auto}");
    }
}

/// With a squelch on, a scan still finds nothing to stop on when no channel
/// it visits has a mode with squelch.
#[test]
fn enabling_scanner_warns_when_no_channel_has_a_mode_with_squelch() {
    use sdr_types::DemodMode::{Cw, Dsb, Nfm};
    const DWELL_MS: u32 = 500;
    for (modes, locked_out, warns) in [
        ([Cw, Dsb], None, true),
        ([Cw, Nfm], None, false),
        ([Cw, Nfm], Some(1), true),
    ] {
        let (dsp_tx, dsp_rx) = mpsc::channel::<DspToUi>();
        let mut state = DspState::new(dsp_tx.clone()).unwrap();
        let mut channels = command_handlers::lrpt_scanner_channels(DWELL_MS);
        for (channel, mode) in channels.iter_mut().zip(modes) {
            channel.demod_mode = mode;
        }
        let locked = locked_out.map(|i: usize| channels[i].key.clone());
        handle_command(&mut state, &dsp_tx, UiToDsp::SetSquelchEnabled(true));
        handle_command(
            &mut state,
            &dsp_tx,
            UiToDsp::UpdateScannerChannels(channels.to_vec()),
        );
        if let Some(key) = locked {
            handle_command(&mut state, &dsp_tx, UiToDsp::LockoutScannerChannel(key));
        }
        let _ = drain(&dsp_rx);
        handle_command(&mut state, &dsp_tx, UiToDsp::SetScannerEnabled(true));
        let warned = drain(&dsp_rx)
            .iter()
            .any(|e| matches!(e, DspToUi::Error(text) if text.contains("squelch")));
        assert_eq!(warned, warns, "{modes:?}, locked out {locked_out:?}");
    }
}
