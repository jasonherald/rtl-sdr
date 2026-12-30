//! Use real controller commands and WAV output without claiming a USB device.
use super::*;
use crate::messages::{IqLoss, IqRecordingSummary, SourceSelectionId};
use sdr_pipeline::source_manager::IqLossSnapshot;
use sdr_types::SourceError;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;

mod idle;

#[derive(Default)]
struct Receiver {
    lost: Arc<Mutex<IqLossSnapshot>>,
    snapshots: Option<mpsc::Sender<()>>,
    reads: Option<mpsc::Sender<Duration>>,
    blocks: VecDeque<IqLoss>,
    tail: IqLoss,
    at_retune: u64,
    read_error: bool,
    off_error: bool,
    /// The stop is the first to find that the receiver failed, and it
    /// confirms that the receiver is released.
    ended: Option<&'static str>,
}

impl Source for Receiver {
    fn name(&self) -> &'static str {
        "test Airspy"
    }
    fn start(&mut self) -> Result<(), SourceError> {
        Ok(())
    }
    fn stop(&mut self) -> Result<(), SourceError> {
        let mut snapshot = self.lost.lock().unwrap();
        snapshot.unplaced_driver += self.tail.driver;
        snapshot.live.bridge += self.tail.bridge;
        if self.off_error {
            return Err(SourceError::ReadFailed("receiver OFF unconfirmed".into()));
        }
        match self.ended {
            Some(why) => Err(SourceError::RxTerminated(why.into())),
            None => Ok(()),
        }
    }
    fn tune(&mut self, _: f64) -> Result<(), SourceError> {
        self.lost.lock().unwrap().unplaced_driver += std::mem::take(&mut self.at_retune);
        Ok(())
    }
    fn sample_rate(&self) -> f64 {
        2_500_000.0
    }
    fn sample_rates(&self) -> &[f64] {
        &[2_500_000.0]
    }
    fn set_sample_rate(&mut self, _: f64) -> Result<(), SourceError> {
        Ok(())
    }
    fn iq_loss(&self) -> Option<IqLossSnapshot> {
        if let Some(snapshots) = &self.snapshots {
            let _ = snapshots.send(());
        }
        Some(*self.lost.lock().unwrap())
    }
    fn read_samples(
        &mut self,
        out: &mut [Complex],
        max_wait: Duration,
    ) -> Result<ReadOutcome, SourceError> {
        if self.read_error {
            Err(SourceError::ReadFailed(
                "Airspy RX ended. USB device disconnected".into(),
            ))
        } else if let Some(marker) = self.blocks.pop_front() {
            self.lost.lock().unwrap().read = marker;
            out[0] = Complex::new(0.25, -0.25);
            Ok(ReadOutcome::from_count(1))
        } else {
            if let Some(reads) = &self.reads {
                let _ = reads.send(max_wait);
                std::thread::sleep(max_wait);
            }
            Ok(ReadOutcome::Idle)
        }
    }
    fn set_gain_profile(&mut self, _manual: bool, _gain_tenths: i32) -> Result<(), SourceError> {
        Ok(())
    }
}

fn setup(receiver: Receiver) -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    setup_with_clock(receiver, Instant::now)
}

/// The session's loss status is opened at this clock's first reading.
fn setup_with_clock(
    receiver: Receiver,
    clock: iq_loss::Clock,
) -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.clock = clock;
    state.source_type = SourceType::Airspy;
    state.source_id = SourceSelectionId(4);
    state.running = true;
    state.source = Some(Box::new(receiver));
    state.iq_loss.open(state.source_id, &tx, (state.clock)());
    let _ = drain(&rx);
    (state, tx, rx)
}

fn summaries(rx: &mpsc::Receiver<DspToUi>) -> Vec<IqRecordingSummary> {
    rx.try_iter()
        .filter_map(|event| match event {
            DspToUi::IqRecordingStopped(summary) => Some(summary),
            _ => None,
        })
        .collect()
}

#[test]
fn airspy_new_wav_excludes_old_losses_and_counts_a_final_overrun_without_a_read() {
    let receiver = Receiver::default();
    let lost = receiver.lost.clone();
    let (mut state, tx, rx) = setup(receiver);
    lost.lock().unwrap().live = loss(8, 12);
    let wav = recording_acars::temp_wav("first-airspy");
    handle_command(&mut state, &tx, UiToDsp::StartIqRecording(wav.path()));
    lost.lock().unwrap().live = loss(131, 17);
    handle_command(&mut state, &tx, UiToDsp::StopIqRecording);
    // GTK resetting the toggle after completion can echo a second Stop.
    handle_command(&mut state, &tx, UiToDsp::StopIqRecording);
    let expected = IqRecordingSummary {
        lost: loss(123, 5),
        possible_gaps: 0,
        write_error: None,
    };
    assert!(expected.warning().unwrap().contains("driver 123, queue 5"));
    assert_eq!(summaries(&rx), [expected]);
    assert!(wav.path().metadata().unwrap().len() >= 44);
    let next = recording_acars::temp_wav("next-airspy");
    handle_command(&mut state, &tx, UiToDsp::StartIqRecording(next.path()));
    handle_command(&mut state, &tx, UiToDsp::StopIqRecording);
    assert_eq!(summaries(&rx), [IqRecordingSummary::default()]);
    assert!(IqRecordingSummary::default().warning().is_none());
}

#[test]
fn airspy_fatal_read_closes_the_wav_before_failed_stop_adds_session_loss() {
    let receiver = Receiver {
        tail: loss(65_536, 11),
        read_error: true,
        off_error: true,
        ..Default::default()
    };
    let (mut state, tx, rx) = setup(receiver);
    let wav = recording_acars::temp_wav("fatal-airspy");
    handle_command(&mut state, &tx, UiToDsp::StartIqRecording(wav.path()));
    let fft = SharedFftBuffer::new(state.frontend.fft_size());
    process_iq_block(&mut state, &tx, &fft);
    assert!(!state.running && state.source.is_none() && state.recording.iq_writer.is_none());
    let mut alerts = vec![];
    let mut summaries = vec![];
    let mut stopped = 0;
    let mut session = vec![];
    for event in drain(&rx) {
        match event {
            DspToUi::ReceiverFailed(reason)
            | DspToUi::ReceiverReleaseFailed(reason)
            | DspToUi::Error(reason) => alerts.push(reason),
            DspToUi::SourceStopped(_) => stopped += 1,
            DspToUi::IqLossChanged { lost, .. } => session.push(lost),
            DspToUi::IqRecordingStopped(summary) => summaries.push(summary.lost),
            _ => {}
        }
    }
    assert_eq!(alerts.len(), 2, "{alerts:?}");
    assert!(alerts[0].contains("disconnected"));
    assert!(alerts[1].contains("OFF unconfirmed"));
    assert_eq!(stopped, 1);
    assert_eq!(summaries, [IqLoss::default()]);
    assert_eq!(session, [loss(65_536, 11)]);
}

/// A receiver whose worker panicked is released like any other: the stop
/// confirms receiver OFF and returns the cause. The user is told once that
/// the receiver failed. No release failure is sent, and none is kept for
/// the quit dialog.
#[test]
fn airspy_stop_that_finds_the_receiver_failed_reports_it_once_and_no_release_failure() {
    const PANICKED: &str = "Airspy RX ended. sample consumer panicked";
    let receiver = Receiver {
        ended: Some(PANICKED),
        ..Default::default()
    };
    let (mut state, tx, rx) = setup(receiver);
    handle_command(&mut state, &tx, UiToDsp::Stop);
    assert!(!state.running && state.source.is_none());
    let events = drain(&rx);
    let failed: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            DspToUi::ReceiverFailed(reason) => Some(reason.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(failed, [PANICKED]);
    let kept = |event: &DspToUi| matches!(event, DspToUi::ReceiverReleaseFailed(_));
    assert!(!events.iter().any(kept), "{events:?}");
    assert!(
        state
            .bias
            .take_shutdown_report()
            .release_failures
            .is_empty()
    );
}

/// A clock that never advances, so that no report interval passes while
/// a test runs, however long the machine takes.
fn stopped_clock() -> Instant {
    static AT: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *AT.get_or_init(Instant::now)
}

/// A clock that is one second later at each reading, which is the
/// interval after which the status reports a changed total again.
fn striding_clock() -> Instant {
    const STRIDE: Duration = Duration::from_secs(1);
    thread_local! {
        static READINGS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    let earlier = READINGS.replace(READINGS.get() + 1);
    stopped_clock() + STRIDE * earlier
}

/// Read five blocks, each with one more lost pair than the one before,
/// then stop. Returns the driver totals that were reported.
fn totals_reported_with(clock: iq_loss::Clock) -> Vec<u64> {
    let receiver = Receiver {
        blocks: [IqLoss::default(); 5].into(),
        ..Default::default()
    };
    let lost = receiver.lost.clone();
    let (mut state, tx, rx) = setup_with_clock(receiver, clock);
    let fft = SharedFftBuffer::new(state.frontend.fft_size());
    for count in 1..=5 {
        lost.lock().unwrap().live.driver = count;
        process_iq_block(&mut state, &tx, &fft);
    }
    handle_command(&mut state, &tx, UiToDsp::Stop);
    rx.try_iter()
        .filter_map(|event| match event {
            DspToUi::IqLossChanged {
                source_id: SourceSelectionId(4),
                lost,
            } => Some(lost.driver),
            _ => None,
        })
        .collect()
}

#[test]
fn airspy_status_reports_first_and_last_totals_without_per_block_events() {
    assert_eq!(totals_reported_with(stopped_clock), [1, 5]);
}

/// The reports follow the controller's clock, not the time a test takes.
#[test]
fn airspy_status_reports_each_total_when_an_interval_passes_between_blocks() {
    assert_eq!(totals_reported_with(striding_clock), [1, 2, 3, 4, 5]);
}

fn loss(driver: u64, bridge: u64) -> IqLoss {
    IqLoss { driver, bridge }
}

#[test]
fn airspy_wav_follows_written_samples_across_a_prequeued_gap_and_a_final_overrun() {
    let before = loss(15, 10);
    let after = loss(25, 17);
    let receiver = Receiver {
        blocks: [before, before, after, after].into(),
        ..Default::default()
    };
    let lost = receiver.lost.clone();
    *lost.lock().unwrap() = IqLossSnapshot {
        live: after,
        queued: after,
        ..Default::default()
    };
    let (mut state, tx, rx) = setup(receiver);
    let fft = SharedFftBuffer::new(state.frontend.fft_size());
    let wav = recording_acars::temp_wav("queued-airspy");
    handle_command(&mut state, &tx, UiToDsp::StartIqRecording(wav.path()));
    for _ in 0..4 {
        process_iq_block(&mut state, &tx, &fft);
    }
    // A later gap is on unwritten data. Only the trailing full-queue loss
    // (2 driver, 4 queue) adds to the gap in the WAV (10 driver, 7 queue).
    *lost.lock().unwrap() = IqLossSnapshot {
        live: loss(38, 25),
        queued: loss(36, 21),
        read: after,
        unplaced_driver: 0,
    };
    handle_command(&mut state, &tx, UiToDsp::StopIqRecording);
    assert_eq!(
        summaries(&rx),
        [IqRecordingSummary {
            lost: loss(12, 11),
            possible_gaps: 0,
            write_error: None
        }]
    );
    assert!(wav.path().metadata().unwrap().len() > 44);
}

#[test]
fn airspy_gap_before_first_written_sample_and_after_last_are_session_only() {
    let first = loss(12, 23);
    let receiver = Receiver {
        blocks: [first, first].into(),
        ..Default::default()
    };
    let lost = receiver.lost.clone();
    let (mut state, tx, rx) = setup(receiver);
    let fft = SharedFftBuffer::new(state.frontend.fft_size());
    let wav = recording_acars::temp_wav("clean-airspy");
    handle_command(&mut state, &tx, UiToDsp::StartIqRecording(wav.path()));
    let later = loss(90, 95);
    *lost.lock().unwrap() = IqLossSnapshot {
        live: later,
        queued: later,
        ..Default::default()
    };
    process_iq_block(&mut state, &tx, &fft);
    process_iq_block(&mut state, &tx, &fft);
    handle_command(&mut state, &tx, UiToDsp::Stop);
    assert_eq!(summaries(&rx), [IqRecordingSummary::default()]);
}

#[test]
fn airspy_retune_reports_older_loss_only_in_session_and_preserves_wav_gaps() {
    let receiver = Receiver {
        blocks: [loss(0, 0), loss(9, 2)].into(),
        at_retune: 65_536,
        ..Default::default()
    };
    let lost = receiver.lost.clone();
    let (mut state, tx, rx) = setup(receiver);
    let fft = SharedFftBuffer::new(state.frontend.fft_size());
    let wav = recording_acars::temp_wav("late-driver-loss");
    handle_command(&mut state, &tx, UiToDsp::StartIqRecording(wav.path()));
    // A drop from before Record becomes visible only on the old run's join.
    handle_command(
        &mut state,
        &tx,
        UiToDsp::Tune {
            id: 1,
            freq_hz: 107_000_000.0,
        },
    );
    assert_eq!(lost.lock().unwrap().unplaced_driver, 65_536);
    process_iq_block(&mut state, &tx, &fft);
    // A gap within the WAV and a final callback dropped at the bridge.
    {
        let mut current = lost.lock().unwrap();
        current.queued = loss(9, 2);
        current.live = loss(12, 6);
    }
    process_iq_block(&mut state, &tx, &fft);
    handle_command(&mut state, &tx, UiToDsp::StopIqRecording);
    let mut session = None;
    let mut wav = vec![];
    for event in drain(&rx) {
        match event {
            DspToUi::IqLossChanged { lost, .. } => session = Some(lost),
            DspToUi::IqRecordingStopped(summary) => wav.push(summary.lost),
            _ => {}
        }
    }
    assert_eq!(session, Some(loss(65_536 + 12, 6)));
    assert_eq!(wav, [loss(12, 6)]);
}
