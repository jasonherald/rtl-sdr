//! Use real controller commands and WAV output without claiming a USB device.
use super::*;
use crate::messages::{IqLoss, IqRecordingSummary, SourceSelectionId};
use sdr_pipeline::source_manager::IqLossSnapshot;
use sdr_types::SourceError;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Receiver {
    lost: Arc<Mutex<IqLossSnapshot>>,
    blocks: VecDeque<IqLoss>,
    tail: IqLoss,
    read_error: bool,
    off_error: bool,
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
        snapshot.total.driver += self.tail.driver;
        snapshot.total.bridge += self.tail.bridge;
        if self.off_error {
            return Err(SourceError::ReadFailed("receiver OFF unconfirmed".into()));
        }
        Ok(())
    }
    fn tune(&mut self, _: f64) -> Result<(), SourceError> {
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
        Some(*self.lost.lock().unwrap())
    }
    fn read_samples(&mut self, out: &mut [Complex]) -> Result<usize, SourceError> {
        if self.read_error {
            Err(SourceError::ReadFailed(
                "Airspy RX ended. USB device disconnected".into(),
            ))
        } else if let Some(marker) = self.blocks.pop_front() {
            self.lost.lock().unwrap().read = marker;
            out[0] = Complex::new(0.25, -0.25);
            Ok(1)
        } else {
            Ok(0)
        }
    }
}

fn setup(receiver: Receiver) -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::Airspy;
    state.source_id = SourceSelectionId(4);
    state.running = true;
    state.source = Some(Box::new(receiver));
    state.iq_loss.open(state.source_id, &tx);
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
    lost.lock().unwrap().total = loss(8, 12);
    let path = recording_acars::temp_wav("first-airspy");
    handle_command(&mut state, &tx, UiToDsp::StartIqRecording(path.clone()));
    lost.lock().unwrap().total = loss(131, 17);
    handle_command(&mut state, &tx, UiToDsp::StopIqRecording);
    // GTK resetting the toggle after completion can echo a second Stop.
    handle_command(&mut state, &tx, UiToDsp::StopIqRecording);
    let expected = IqRecordingSummary {
        lost: loss(123, 5),
        write_error: None,
    };
    assert!(expected.warning().unwrap().contains("driver 123, queue 5"));
    assert_eq!(summaries(&rx), [expected]);
    assert!(path.metadata().unwrap().len() >= 44);
    let next = recording_acars::temp_wav("next-airspy");
    handle_command(&mut state, &tx, UiToDsp::StartIqRecording(next));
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
    let path = recording_acars::temp_wav("fatal-airspy");
    handle_command(&mut state, &tx, UiToDsp::StartIqRecording(path));
    let fft = SharedFftBuffer::new(state.frontend.fft_size());
    process_iq_block(&mut state, &tx, &fft);
    assert!(!state.running && state.source.is_none() && state.iq_writer.is_none());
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

#[test]
fn airspy_status_reports_first_and_last_totals_without_per_block_events() {
    let receiver = Receiver::default();
    let lost = receiver.lost.clone();
    let (mut state, tx, rx) = setup(receiver);
    let fft = SharedFftBuffer::new(state.frontend.fft_size());
    for count in 1..=5 {
        lost.lock().unwrap().total.driver = count;
        process_iq_block(&mut state, &tx, &fft);
    }
    handle_command(&mut state, &tx, UiToDsp::Stop);
    let counts: Vec<_> = rx
        .try_iter()
        .filter_map(|event| match event {
            DspToUi::IqLossChanged {
                source_id: SourceSelectionId(4),
                lost,
            } => Some(lost.driver),
            _ => None,
        })
        .collect();
    assert_eq!(counts, [1, 5]);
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
        total: after,
        queued: after,
        ..Default::default()
    };
    let (mut state, tx, rx) = setup(receiver);
    let fft = SharedFftBuffer::new(state.frontend.fft_size());
    let path = recording_acars::temp_wav("queued-airspy");
    handle_command(&mut state, &tx, UiToDsp::StartIqRecording(path.clone()));
    for _ in 0..4 {
        process_iq_block(&mut state, &tx, &fft);
    }
    // A later gap is on unwritten data. Only the trailing full-queue loss
    // (2 driver, 4 queue) adds to the gap in the WAV (10 driver, 7 queue).
    *lost.lock().unwrap() = IqLossSnapshot {
        total: loss(38, 25),
        queued: loss(36, 21),
        read: after,
    };
    handle_command(&mut state, &tx, UiToDsp::StopIqRecording);
    assert_eq!(
        summaries(&rx),
        [IqRecordingSummary {
            lost: loss(12, 11),
            write_error: None
        }]
    );
    assert!(path.metadata().unwrap().len() > 44);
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
    let path = recording_acars::temp_wav("clean-airspy");
    handle_command(&mut state, &tx, UiToDsp::StartIqRecording(path));
    let later = loss(90, 95);
    *lost.lock().unwrap() = IqLossSnapshot {
        total: later,
        queued: later,
        ..Default::default()
    };
    process_iq_block(&mut state, &tx, &fft);
    process_iq_block(&mut state, &tx, &fft);
    handle_command(&mut state, &tx, UiToDsp::Stop);
    assert_eq!(summaries(&rx), [IqRecordingSummary::default()]);
}
