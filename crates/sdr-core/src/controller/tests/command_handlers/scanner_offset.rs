use super::*;
use sdr_dsp::voice_squelch::VoiceSquelchMode;
use sdr_radio::af_chain::CtcssMode;
use sdr_types::DemodMode;

mod hop_outcomes;
mod voice_squelch_choice;

fn start_scan(
    source: SourceType,
    initial_mode: DemodMode,
    offset: f64,
    reject_tune: bool,
) -> (DspState, Vec<DspToUi>) {
    let receiver = RecordingSource {
        reject_tune,
        ..Default::default()
    };
    start_scan_on(source, Box::new(receiver), initial_mode, offset)
}

/// A running `receiver` of type `source`, with the scanner enabled on one
/// NFM channel at 146.52 MHz. Returns the events of the first hop.
fn start_scan_on(
    source: SourceType,
    receiver: Box<dyn Source>,
    initial_mode: DemodMode,
    offset: f64,
) -> (DspState, Vec<DspToUi>) {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = source;
    state.source = Some(receiver);
    state.running = true;
    handle_command(&mut state, &tx, UiToDsp::SetDemodMode(initial_mode));
    handle_command(&mut state, &tx, UiToDsp::SetVfoOffset(offset));
    assert_eq!(state.channel.vfo_offset, offset);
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
        assert_eq!(state.center_freq + state.channel.vfo_offset, 146_520_000.0);
        assert_eq!(state.channel.vfo_offset, 0.0);
        let updates = events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    DspToUi::VfoOffsetAdjusted(_) | DspToUi::ScannerActiveChannelChanged { .. }
                )
            })
            .collect::<Vec<_>>();
        assert!(
            matches!(
                updates.as_slice(),
                [
                    DspToUi::VfoOffsetAdjusted(0.0),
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
            .channel
            .vfo
            .as_mut()
            .unwrap()
            .process(&input, &mut output)
            .unwrap();
        assert!(count > 0);
        assert!(output[count / 2..count].iter().all(|s| s.amplitude() > 0.9));
    }
}

/// A hop to a channel of another mode can change the frontend decimation,
/// and with it the rate that the status bar shows (#1064). The channel of
/// `start_scan` is NFM.
#[test]
fn scanner_mode_hop_publishes_the_effective_rate() {
    /// The frontend decimation of NFM at the rate of `start_scan`.
    const NFM_DECIMATION: f64 = 32.0;
    let wideband = start_scan(SourceType::Airspy, DemodMode::Wfm, 0.0, false);
    let (state, events) = &wideband;
    assert_eq!(state.radio.current_mode(), DemodMode::Nfm);
    let narrowband_rate = state.frontend.effective_sample_rate();
    assert_eq!(
        narrowband_rate,
        state.sample_rate / NFM_DECIMATION,
        "the hop changed it"
    );
    assert_eq!(rates_reported(events), [narrowband_rate]);

    // Within one mode nothing changes. RAW is another mode, with the
    // ratio of NFM.
    for same_rate in [DemodMode::Nfm, DemodMode::Raw] {
        let (state, events) = start_scan(SourceType::Airspy, same_rate, 0.0, false);
        assert_eq!(state.radio.current_mode(), DemodMode::Nfm);
        let reports = rates_reported(&events);
        assert!(reports.is_empty(), "{same_rate:?}: {reports:?}");
    }
}

#[test]
fn already_centered_hop_does_not_emit_a_redundant_offset() {
    let (state, events) = start_scan(SourceType::Airspy, DemodMode::Nfm, 0.0, false);
    assert_eq!(state.center_freq, 146_520_000.0);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, DspToUi::VfoOffsetAdjusted(_)))
    );
}

#[test]
fn rejected_hop_keeps_the_previous_center_and_offset() {
    for source in [SourceType::Airspy, SourceType::RtlSdr] {
        let (state, events) = start_scan(source, DemodMode::Wfm, -20_000.0, true);
        assert_eq!(state.center_freq, DEFAULT_CENTER_FREQ);
        assert_eq!(state.channel.vfo_offset, -20_000.0);
        assert_eq!(state.radio.current_mode(), DemodMode::Wfm);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, DspToUi::ScannerRetuneFailed(_)))
        );
        assert!(!events.iter().any(|event| matches!(
            event,
            DspToUi::VfoOffsetAdjusted(_)
                | DspToUi::ScannerActiveChannelChanged { key: Some(_), .. }
        )));
        // The channel is NFM. The refused hop left the decimation of WFM
        // in place, and reports no other rate (#1064).
        let reports = rates_reported(&events);
        assert!(reports.is_empty(), "{source:?}: {reports:?}");
    }
}

#[test]
fn wefax_reset_depends_on_the_received_frequency() {
    for (target, keep_chart) in [(4_235_000, false), (4_235_500, true)] {
        let (mut state, tx, _rx) = wefax_chart_in_progress();
        state.channel.vfo_offset = 500.0;
        let hop = sdr_scanner::ScannerCommand::Retune {
            freq_hz: target,
            demod_mode: DemodMode::Wefax,
            bandwidth: state.channel.bandwidth,
            ctcss: None,
            voice_squelch: None,
        };
        apply_scanner_commands(&mut state, &tx, vec![hop]);
        assert_wefax_chart(&state, keep_chart);
        assert_eq!(state.channel.vfo_offset, 0.0);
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
        let old_bandwidth = state.channel.bandwidth;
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
        assert_eq!(state.channel.vfo_offset, 20_000.0);
        assert_eq!(state.radio.current_mode(), mode);
        assert_eq!(state.channel.bandwidth, old_bandwidth);
        assert_eq!(state.frontend.decim_ratio(), old_ratio);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, DspToUi::ScannerRetuneFailed(_)))
        );
        assert!(!events.iter().any(|event| matches!(
            event,
            DspToUi::VfoOffsetAdjusted(_)
                | DspToUi::ScannerActiveChannelChanged { key: Some(_), .. }
        )));
    }
}

fn stop_tune_and_stop_again() -> Vec<DspToUi> {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::Airspy;
    state.running = true;
    state.source = Some(Box::new(RecordingSource::default()));
    let [_, mut channel] = lrpt_scanner_channels(500);
    channel.bandwidth = 12_500.0;
    channel.ctcss = Some(CtcssMode::Tone(123.0));
    channel.voice_squelch = Some(VoiceSquelchMode::Snr { threshold_db: 8.0 });
    for cmd in [
        UiToDsp::UpdateScannerChannels(vec![channel]),
        UiToDsp::SetScannerEnabled(true),
        UiToDsp::SetScannerEnabled(false),
        UiToDsp::Tune {
            id: 42,
            freq_hz: 162_550_000.0,
        },
        UiToDsp::SetScannerEnabled(false),
    ] {
        handle_command(&mut state, &tx, cmd);
    }
    drain(&rx)
}

#[test]
fn scanner_stop_reports_actual_settings_before_the_next_tune_even_when_already_idle() {
    let events: Vec<_> = stop_tune_and_stop_again()
        .into_iter()
        .filter(|m| {
            matches!(
                m,
                DspToUi::ScannerActiveChannelChanged { key: Some(_), .. }
                    | DspToUi::ScannerStopped(_)
                    | DspToUi::TuneResult { result: Ok(()), .. }
            )
        })
        .collect();
    let before = crate::messages::ScannerTune {
        center_hz: 146_520_000.0,
        mode: DemodMode::Nfm,
        bandwidth: 12_500.0,
        vfo_hz: 0.0,
        ctcss: CtcssMode::Tone(123.0),
        ctcss_sustained: false,
        // The user's own setting: the channel's ended with the scan.
        voice_squelch: VoiceSquelchMode::Off,
        voice_squelch_open: true,
    };
    let after = crate::messages::ScannerTune {
        center_hz: 162_550_000.0,
        ..before
    };
    assert!(
        matches!(events.as_slice(), [
            DspToUi::ScannerActiveChannelChanged { .. },
            DspToUi::ScannerStopped(first),
            DspToUi::TuneResult { id: 42, result: Ok(()) },
            DspToUi::ScannerStopped(second),
        ] if *first == before && *second == after),
        "unexpected scanner events {events:?}"
    );
}

#[test]
fn a_center_hop_discards_only_the_partial_display_fft() {
    let (tx, _rx) = mpsc::channel();
    let mut state = DspState::new(tx).unwrap();
    let half = state.frontend.fft_size() / 2;
    let iq = vec![Complex::default(); half];
    let mut output = iq.clone();
    let mut fft = vec![0.0; half * 2];
    let mut feed = |state: &mut DspState| {
        state
            .frontend
            .process(&iq, &mut output, &mut fft)
            .unwrap()
            .1
    };
    assert!(!feed(&mut state));
    let next = state.center_freq + 50_000.0;
    source::commit_center_tune(&mut state, next);
    assert!(!feed(&mut state));
    source::commit_center_tune(&mut state, next);
    assert!(feed(&mut state));
}

#[test]
fn lrpt_scanner_stops_on_lost_rtl_tune_without_publishing_the_failed_hop() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.running = true;
    state.source_type = SourceType::RtlSdr;
    state.source = Some(Box::new(RecordingSource {
        fail_restore: true,
        ..Default::default()
    }));
    let before = state.center_freq;
    handle_command(
        &mut state,
        &tx,
        UiToDsp::UpdateScannerChannels(lrpt_scanner_channels(500).to_vec()),
    );
    handle_command(&mut state, &tx, UiToDsp::SetScannerEnabled(true));
    let events = drain(&rx);
    assert!(!state.running && state.source.is_none());
    assert!(!state.scan.scanner.is_enabled());
    assert!((state.center_freq - before).abs() < f64::EPSILON);
    assert!(events.iter().any(|msg| matches!(msg,
        DspToUi::ScannerTuneLost(Some(text)) if text.contains("PLL unlocked") && text.contains("device lost")
    )));
    assert!(matches!(events.last(), Some(DspToUi::SourceStopped(_))));
    assert!(!events.iter().any(|msg| matches!(
        msg,
        DspToUi::ScannerActiveChannelChanged { key: Some(_), .. }
    )));
}

/// #1240 — a hop sets the channel's mode and never sends the squelch, and a
/// squelch that is off reports no carrier to the scanner.
#[test]
fn a_scan_hop_through_a_mode_without_squelch_keeps_the_squelch_for_the_next_channel() {
    let (mut state, _) = start_scan(SourceType::Airspy, DemodMode::Nfm, 0.0, false);
    let (tx, _rx) = mpsc::channel();
    handle_command(&mut state, &tx, UiToDsp::SetSquelchEnabled(true));
    for channel in lrpt_scanner_channels(500) {
        let squelch_allowed = channel.demod_mode == DemodMode::Nfm;
        let hop = sdr_scanner::ScannerCommand::Retune {
            freq_hz: channel.key.frequency_hz,
            demod_mode: channel.demod_mode,
            bandwidth: channel.bandwidth,
            ctcss: None,
            voice_squelch: None,
        };
        apply_scanner_commands(&mut state, &tx, vec![hop]);
        assert_eq!(state.radio.current_mode(), channel.demod_mode);
        assert_eq!(state.radio.if_chain().squelch_active(), squelch_allowed);
    }
}
