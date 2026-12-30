//! What a Sequential scanner hop does with each answer of the receiver's
//! tune, on the Airspy and on the other sources (#1093).
use super::*;
use sdr_types::SourceError;
use std::sync::{Arc, Mutex};

/// The channel that `start_scan_on` hops to, which is also the second of
/// `lrpt_scanner_channels`.
const CHANNEL_HZ: f64 = 146_520_000.0;
/// The first of `lrpt_scanner_channels`.
const FIRST_CHANNEL_HZ: f64 = 137_900_000.0;

/// A receiver that answers every tune with "not running", as the Airspy's
/// adapter does once its stream is gone. It records the tunes it was asked
/// for.
#[derive(Default)]
struct EndedStream {
    tunes: Arc<Mutex<Vec<f64>>>,
    /// Answer that the receiver is unplugged instead.
    unplugged: bool,
}

impl Source for EndedStream {
    fn name(&self) -> &'static str {
        "ended"
    }
    fn sample_rates(&self) -> &[f64] {
        &[2_500_000.0]
    }
    fn start(&mut self) -> Result<(), SourceError> {
        Ok(())
    }
    fn stop(&mut self) -> Result<(), SourceError> {
        Ok(())
    }
    fn read_samples(
        &mut self,
        _buf: &mut [Complex],
        _max_wait: std::time::Duration,
    ) -> Result<ReadOutcome, SourceError> {
        Ok(ReadOutcome::Idle)
    }
    fn sample_rate(&self) -> f64 {
        2_500_000.0
    }
    fn set_sample_rate(&mut self, _rate: f64) -> Result<(), SourceError> {
        Ok(())
    }
    fn tune(&mut self, frequency_hz: f64) -> Result<(), SourceError> {
        self.tunes.lock().unwrap().push(frequency_hz);
        if self.unplugged {
            return Err(SourceError::Disconnected {
                cause: "gone".into(),
            });
        }
        Err(SourceError::NotRunning)
    }
    fn set_gain_profile(&mut self, _manual: bool, _gain_tenths: i32) -> Result<(), SourceError> {
        Ok(())
    }
}

/// The mode and the bandwidth of a radio that was put in `mode` and then
/// left alone.
fn untouched(mode: DemodMode) -> (DemodMode, f64) {
    let (tx, _rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    handle_command(&mut state, &tx, UiToDsp::SetDemodMode(mode));
    (state.radio.current_mode(), state.channel.bandwidth)
}

/// The text of the one "scanner stopped" message in `events`.
fn lost_text(events: &[DspToUi]) -> &str {
    let texts: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            DspToUi::ScannerTuneLost(text) => text.as_deref(),
            _ => None,
        })
        .collect();
    assert_eq!(texts.len(), 1, "{events:?}");
    texts[0]
}

/// The scan and the source have stopped, and nothing of the channel was
/// applied: the centre, the mode and the bandwidth are the ones from before
/// the hop, no rate was reported and no channel was published.
fn assert_scan_lost(state: &DspState, events: &[DspToUi], mode_before: DemodMode) {
    assert!(!state.running && state.source.is_none(), "{events:?}");
    assert!(!state.scan.scanner.is_enabled());
    assert!(!state.scan.retune_failed && !state.scan.muted);
    assert_eq!(state.center_freq, DEFAULT_CENTER_FREQ);
    assert_eq!(
        (state.radio.current_mode(), state.channel.bandwidth),
        untouched(mode_before)
    );
    assert_eq!(rates_reported(events).len(), 0, "{events:?}");
    assert!(matches!(events.last(), Some(DspToUi::SourceStopped(_))));
    assert!(!events.iter().any(|event| matches!(
        event,
        DspToUi::ScannerActiveChannelChanged { key: Some(_), .. } | DspToUi::ScannerRetuneFailed(_)
    )));
}

/// The two ways a hop prepares its channel: the mode has to change, or it
/// is already the channel's.
const MODES_BEFORE: [DemodMode; 2] = [DemodMode::Wfm, DemodMode::Nfm];

/// The Airspy's hop uses `tune`, which restores the old frequency itself
/// when the new one is refused. A restore that fails too leaves no usable
/// stream. The only test of that for a hop selected the RTL-SDR.
#[test]
fn an_airspy_hop_that_cannot_restore_its_tune_stops_the_scan_and_the_source() {
    for mode in MODES_BEFORE {
        let lost = RecordingSource {
            fail_restore: true,
            ..Default::default()
        };
        let tunes = Arc::clone(&lost.tunes);

        let (state, events) = start_scan_on(SourceType::Airspy, Box::new(lost), mode, 0.0);

        assert_scan_lost(&state, &events, mode);
        assert_eq!(
            lost_text(&events),
            "Scanner stopped. Tune failed: PLL unlocked. \
             The previous setting could not be restored (device lost)"
        );
        assert_eq!(*tunes.lock().unwrap(), [CHANNEL_HZ], "tuned once");
    }
}

/// "Not running" from an open Airspy means that its stream is gone. The
/// hop counted a refused channel then, and the next read stopped the
/// source with the bare words "not running" and the scanner still switched
/// on. Now the hop ends the scan itself and says what happened.
#[test]
fn an_airspy_hop_on_an_ended_stream_stops_the_scan_and_the_source() {
    for mode in MODES_BEFORE {
        let ended = EndedStream::default();
        let tunes = Arc::clone(&ended.tunes);

        let (state, events) = start_scan_on(SourceType::Airspy, Box::new(ended), mode, 0.0);

        assert_scan_lost(&state, &events, mode);
        assert_eq!(
            lost_text(&events),
            "Scanner stopped. Airspy reception has ended. Press Play to start it again."
        );
        assert_eq!(*tunes.lock().unwrap(), [CHANNEL_HZ], "tuned once");
    }
}

#[test]
fn an_airspy_hop_on_an_unplugged_receiver_stops_the_scan_and_the_source() {
    for mode in MODES_BEFORE {
        let gone = EndedStream {
            unplugged: true,
            ..Default::default()
        };

        let (state, events) = start_scan_on(SourceType::Airspy, Box::new(gone), mode, 0.0);

        assert_scan_lost(&state, &events, mode);
        // The scanner's switch goes off, and the text is in the message
        // for the lost connection.
        let switched_off = |event: &&DspToUi| matches!(event, DspToUi::ScannerTuneLost(None));
        assert_eq!(events.iter().filter(switched_off).count(), 1);
    }
}

/// The rule is the Airspy's. No other source answers a hop this way
/// today. If one did, the answer would not say that its stream is gone:
/// an `rtl_tcp` client gives it to a live tune while it has no connection.
#[test]
fn a_hop_refused_as_not_running_by_another_source_is_an_ordinary_refusal() {
    for source in [
        SourceType::RtlSdr,
        SourceType::RtlTcp,
        SourceType::Network,
        SourceType::File,
    ] {
        let (state, events) = start_scan_on(
            source,
            Box::new(EndedStream::default()),
            DemodMode::Wfm,
            0.0,
        );

        assert!(state.running && state.source.is_some(), "{source:?}");
        assert!(state.scan.scanner.is_enabled(), "{source:?}");
        assert!(
            events
                .iter()
                .any(|event| matches!(event, DspToUi::ScannerRetuneFailed(_))),
            "{source:?}: {events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, DspToUi::ScannerTuneLost(_))),
            "{source:?}: {events:?}"
        );
    }
}

/// Which of the receiver's two tunes a hop calls. A running RTL-SDR takes
/// the live one, which recovers a failed write. Every other hop takes the
/// plain one, and no test said which.
#[test]
fn a_hop_calls_the_tune_of_its_receiver() {
    for (source, live) in [
        (SourceType::Airspy, false),
        (SourceType::RtlSdr, true),
        (SourceType::RtlTcp, false),
    ] {
        let receiver = RecordingSource::default();
        let tunes = Arc::clone(&receiver.tunes);
        let live_tunes = Arc::clone(&receiver.live_tunes);

        let (state, _) = start_scan_on(source, Box::new(receiver), DemodMode::Wfm, 0.0);

        assert!(state.running);
        // The live tune of the recording receiver goes on to the plain one.
        assert_eq!(*tunes.lock().unwrap(), [CHANNEL_HZ], "{source:?}");
        let expected: &[f64] = if live { &[CHANNEL_HZ] } else { &[] };
        assert_eq!(*live_tunes.lock().unwrap(), expected, "{source:?}");
    }
}

/// Let `ms` milliseconds of samples pass for the scanner, and do what it
/// asks for.
fn let_pass(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, ms: u32) {
    /// One sample per millisecond makes each tick's duration exact.
    const ONE_SAMPLE_PER_MS_HZ: u32 = 1_000;
    let tick = sdr_scanner::ScannerEvent::SampleTick {
        samples_consumed: ms,
        sample_rate_hz: std::num::NonZeroU32::new(ONE_SAMPLE_PER_MS_HZ).unwrap(),
    };
    let commands = state.scan.scanner.handle_event(tick);
    apply_scanner_commands(state, tx, commands);
}

/// A channel that the Airspy refuses costs that hop and no more: the scan
/// goes on, and the next channel is tuned and published.
#[test]
fn after_a_refused_airspy_hop_the_next_hop_succeeds() {
    const DWELL_MS: u32 = 500;
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.running = true;
    state.source_type = SourceType::Airspy;
    let refusing = RecordingSource {
        reject_tune: true,
        ..Default::default()
    };
    let refused = Arc::clone(&refusing.tunes);
    state.source = Some(Box::new(refusing));
    let channels = lrpt_scanner_channels(DWELL_MS);
    for command in [
        UiToDsp::UpdateScannerChannels(channels.to_vec()),
        UiToDsp::SetScannerEnabled(true),
    ] {
        handle_command(&mut state, &tx, command);
    }
    assert_eq!(*refused.lock().unwrap(), [FIRST_CHANNEL_HZ]);
    assert!(state.scan.retune_failed && state.running);
    assert_eq!(state.center_freq, DEFAULT_CENTER_FREQ);
    let _ = drain(&rx);

    // The receiver takes the next channel. Nothing is heard on the
    // refused one, so the scan leaves it when its dwell is over.
    let accepting = RecordingSource::default();
    let accepted = Arc::clone(&accepting.tunes);
    state.source = Some(Box::new(accepting));
    for ms in [sdr_scanner::SETTLE_MS, DWELL_MS] {
        let_pass(&mut state, &tx, ms);
    }

    let next = &channels[1].key;
    let events = drain(&rx);
    assert_eq!(*accepted.lock().unwrap(), [CHANNEL_HZ]);
    assert!(!state.scan.retune_failed && state.scan.scanner.is_enabled());
    assert_eq!(state.center_freq, CHANNEL_HZ);
    assert!(
        events.iter().any(|event| matches!(event,
            DspToUi::ScannerActiveChannelChanged { key: Some(key), .. } if key == next
        )),
        "{events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, DspToUi::ScannerRetuneFailed(_))),
        "{events:?}"
    );
}
