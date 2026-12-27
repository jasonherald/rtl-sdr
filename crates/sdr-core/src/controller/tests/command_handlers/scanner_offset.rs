use super::*;
use sdr_types::DemodMode;

fn start_scan(
    source: SourceType,
    initial_mode: DemodMode,
    offset: f64,
    reject_tune: bool,
) -> (DspState, Vec<DspToUi>) {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = source;
    state.source = Some(Box::new(RecordingSource {
        reject_tune,
        ..Default::default()
    }));
    state.running = true;
    handle_command(&mut state, &tx, UiToDsp::SetDemodMode(initial_mode));
    handle_command(&mut state, &tx, UiToDsp::SetVfoOffset(offset));
    assert_eq!(state.vfo_offset, offset);
    let [_, mut channel] = lrpt_scanner_channels(500);
    channel.bandwidth = 12_500.0;
    handle_command(
        &mut state,
        &tx,
        UiToDsp::UpdateScannerChannels(vec![channel]),
    );
    drain(&rx);
    handle_command(&mut state, &tx, UiToDsp::SetScannerEnabled(true));
    (state, drain(&rx))
}

#[test]
fn accepted_hop_clears_the_mixer_and_echoes_zero_before_the_channel() {
    for (source, mode, offset) in [
        (SourceType::Airspy, DemodMode::Nfm, 20_000.0),
        (SourceType::RtlSdr, DemodMode::Nfm, -20_000.0),
        (SourceType::RtlSdr, DemodMode::Wfm, 50_000.0),
        (SourceType::Airspy, DemodMode::Wfm, -50_000.0),
    ] {
        let (mut state, events) = start_scan(source, mode, offset, false);
        assert_eq!(state.center_freq + state.vfo_offset, 146_520_000.0);
        assert_eq!(state.vfo_offset, 0.0);
        let updates = events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    DspToUi::VfoOffsetChanged(_) | DspToUi::ScannerActiveChannelChanged { .. }
                )
            })
            .collect::<Vec<_>>();
        assert!(
            matches!(
                updates.as_slice(),
                [
                    DspToUi::VfoOffsetChanged(0.0),
                    DspToUi::ScannerActiveChannelChanged {
                        key: Some(_),
                        freq_hz: 146_520_000,
                        demod_mode: DemodMode::Nfm,
                        ..
                    }
                ]
            ),
            "{events:?}"
        );

        // A carrier at the new hardware center must pass the actual 12.5 kHz
        // filter. Merely clearing the cached offset would leave it attenuated.
        let input = vec![Complex::new(1.0, 0.0); 4096];
        let mut output = vec![Complex::default(); 8192];
        let count = state
            .vfo
            .as_mut()
            .unwrap()
            .process(&input, &mut output)
            .unwrap();
        assert!(count > 0);
        assert!(output[count / 2..count].iter().all(|s| s.amplitude() > 0.9));
    }
}

#[test]
fn already_centered_hop_does_not_emit_a_redundant_offset() {
    let (state, events) = start_scan(SourceType::Airspy, DemodMode::Nfm, 0.0, false);
    assert_eq!(state.center_freq, 146_520_000.0);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, DspToUi::VfoOffsetChanged(_)))
    );
}

#[test]
fn rejected_hop_keeps_the_previous_center_and_offset() {
    for source in [SourceType::Airspy, SourceType::RtlSdr] {
        let (state, events) = start_scan(source, DemodMode::Wfm, -20_000.0, true);
        assert_eq!(state.center_freq, DEFAULT_CENTER_FREQ);
        assert_eq!(state.vfo_offset, -20_000.0);
        assert_eq!(state.radio.current_mode(), DemodMode::Wfm);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, DspToUi::ScannerRetuneFailed(_)))
        );
        assert!(!events.iter().any(|event| matches!(
            event,
            DspToUi::VfoOffsetChanged(_)
                | DspToUi::ScannerActiveChannelChanged { key: Some(_), .. }
        )));
    }
}

#[test]
fn wefax_reset_depends_on_the_received_frequency() {
    for (target, keep_chart) in [(4_235_000, false), (4_235_500, true)] {
        let (mut state, tx, _rx) = wefax_chart_in_progress();
        state.vfo_offset = 500.0;
        let hop = sdr_scanner::ScannerCommand::Retune {
            freq_hz: target,
            demod_mode: DemodMode::Wefax,
            bandwidth: state.bandwidth,
            ctcss: None,
            voice_squelch: None,
        };
        apply_scanner_commands(&mut state, &tx, vec![hop]);
        assert_wefax_chart(&state, keep_chart);
        assert_eq!(state.vfo_offset, 0.0);
    }
}

#[test]
fn invalid_channel_filter_rejects_the_hop_before_hardware_tuning() {
    for mode in [DemodMode::Wfm, DemodMode::Nfm] {
        let (tx, rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        let source = RecordingSource::default();
        let tunes = source.tunes.clone();
        state.source = Some(Box::new(source));
        state.running = true;
        handle_command(&mut state, &tx, UiToDsp::SetDemodMode(mode));
        handle_command(&mut state, &tx, UiToDsp::SetVfoOffset(20_000.0));
        let old_bandwidth = state.bandwidth;
        let old_ratio = state.frontend.decim_ratio();
        let [_, mut channel] = lrpt_scanner_channels(500);
        channel.bandwidth = -1.0;
        handle_command(
            &mut state,
            &tx,
            UiToDsp::UpdateScannerChannels(vec![channel]),
        );
        drain(&rx);
        handle_command(&mut state, &tx, UiToDsp::SetScannerEnabled(true));
        let events = drain(&rx);
        assert!(tunes.lock().unwrap().is_empty());
        assert_eq!(state.center_freq, DEFAULT_CENTER_FREQ);
        assert_eq!(state.vfo_offset, 20_000.0);
        assert_eq!(state.radio.current_mode(), mode);
        assert_eq!(state.bandwidth, old_bandwidth);
        assert_eq!(state.frontend.decim_ratio(), old_ratio);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, DspToUi::ScannerRetuneFailed(_)))
        );
        assert!(!events.iter().any(|event| matches!(
            event,
            DspToUi::VfoOffsetChanged(_)
                | DspToUi::ScannerActiveChannelChanged { key: Some(_), .. }
        )));
    }
}
