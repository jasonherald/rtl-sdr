//! An IQ recording from a receiver that cannot count what it lost (#1215).
//! The local RTL-SDR knows only that its stream may have a gap: its
//! continuity marker changes. Real controller commands and a real WAV,
//! with a test receiver. No test claims a USB device.
use super::*;
use crate::messages::IqRecordingSummary;
use sdr_types::SourceError;
use std::collections::VecDeque;

/// The marker of a stream without a gap, and after each restart.
const STEADY: u64 = 7;
const RESTARTED: u64 = 8;
const RESTARTED_AGAIN: u64 = 9;

const RATE_HZ: f64 = 2_400_000.0;

/// Counts no loss and has a continuity marker, as the local RTL-SDR
/// does. Each queued block is read at the marker queued for it.
struct Receiver {
    blocks: VecDeque<u64>,
    segment: u64,
}

impl Source for Receiver {
    fn name(&self) -> &'static str {
        "test RTL-SDR"
    }
    fn start(&mut self) -> Result<(), SourceError> {
        Ok(())
    }
    fn stop(&mut self) -> Result<(), SourceError> {
        Ok(())
    }
    fn tune(&mut self, _: f64) -> Result<(), SourceError> {
        Ok(())
    }
    fn sample_rate(&self) -> f64 {
        RATE_HZ
    }
    fn sample_rates(&self) -> &[f64] {
        &[RATE_HZ]
    }
    fn set_sample_rate(&mut self, _: f64) -> Result<(), SourceError> {
        Ok(())
    }
    fn read_segment(&self) -> Option<u64> {
        Some(self.segment)
    }
    fn read_samples(
        &mut self,
        out: &mut [Complex],
        _: Duration,
    ) -> Result<ReadOutcome, SourceError> {
        let Some(segment) = self.blocks.pop_front() else {
            return Ok(ReadOutcome::Idle);
        };
        self.segment = segment;
        out[0] = Complex::new(0.25, -0.25);
        Ok(ReadOutcome::from_count(1))
    }
    fn set_gain_profile(&mut self, _manual: bool, _gain_tenths: i32) -> Result<(), SourceError> {
        Ok(())
    }
}

/// An engine that plays the test receiver.
struct Session {
    state: DspState,
    tx: mpsc::Sender<DspToUi>,
    rx: mpsc::Receiver<DspToUi>,
    fft: SharedFftBuffer,
}

impl Session {
    /// The receiver will deliver one block at each of `markers`.
    fn playing(markers: &[u64]) -> Self {
        let (tx, rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        state.source_type = SourceType::RtlSdr;
        state.running = true;
        state.source = Some(Box::new(Receiver {
            blocks: markers.iter().copied().collect(),
            segment: STEADY,
        }));
        state.iq_loss.open(state.source_id, &tx, (state.clock)());
        let fft = SharedFftBuffer::new(state.frontend.fft_size());
        let _ = drain(&rx);
        Self { state, tx, rx, fft }
    }

    /// Reads `count` blocks, which an open WAV receives.
    fn read(&mut self, count: usize) {
        for _ in 0..count {
            process_iq_block(&mut self.state, &self.tx, &self.fft);
        }
    }

    /// Opens a WAV. Keep the result until the WAV is closed.
    fn record(&mut self, name: &str) -> recording_acars::TempWav {
        let wav = recording_acars::temp_wav(name);
        handle_command(
            &mut self.state,
            &self.tx,
            UiToDsp::StartIqRecording(wav.path()),
        );
        wav
    }

    /// Closes the WAV and returns its one summary.
    fn finish(&mut self) -> IqRecordingSummary {
        handle_command(&mut self.state, &self.tx, UiToDsp::StopIqRecording);
        let mut summaries = drain(&self.rx).into_iter().filter_map(|event| match event {
            DspToUi::IqRecordingStopped(summary) => Some(summary),
            _ => None,
        });
        let summary = summaries.next().expect("a summary");
        assert!(summaries.next().is_none(), "one summary for one WAV");
        summary
    }
}

/// The summary of a WAV with `possible_gaps` and nothing else to report.
fn with_possible_gaps(possible_gaps: u64) -> IqRecordingSummary {
    IqRecordingSummary {
        possible_gaps,
        ..Default::default()
    }
}

#[test]
fn rtl_sdr_recording_across_a_stream_restart_warns_of_a_possible_gap() {
    let mut session = Session::playing(&[STEADY, RESTARTED, RESTARTED]);
    let _wav = session.record("rtl-sdr-restart");
    session.read(3);
    let summary = session.finish();
    assert_eq!(summary, with_possible_gaps(1));
    assert_eq!(
        summary.warning().as_deref(),
        Some("IQ recording may have gaps. The receiver reported 1 possible gap")
    );
}

#[test]
fn rtl_sdr_recording_without_a_restart_does_not_warn() {
    let mut session = Session::playing(&[STEADY; 3]);
    let wav = session.record("rtl-sdr-steady");
    session.read(3);
    let summary = session.finish();
    assert_eq!(summary, IqRecordingSummary::default());
    assert!(summary.warning().is_none());
    // The blocks did reach the file: the header alone is 44 bytes.
    assert!(wav.path().metadata().unwrap().len() > 44);
}

#[test]
fn each_restart_between_two_recorded_blocks_is_one_possible_gap() {
    let mut session = Session::playing(&[STEADY, RESTARTED, RESTARTED, RESTARTED_AGAIN]);
    let _wav = session.record("rtl-sdr-two-restarts");
    session.read(4);
    let summary = session.finish();
    assert_eq!(summary, with_possible_gaps(2));
    assert_eq!(
        summary.warning().as_deref(),
        Some("IQ recording may have gaps. The receiver reported 2 possible gaps")
    );
}

/// A gap before the first sample of a WAV is not in it, whether the
/// stream restarted before the WAV opened or before its first block.
#[test]
fn a_restart_before_the_first_recorded_block_is_not_the_recordings() {
    let mut session = Session::playing(&[STEADY, RESTARTED, RESTARTED_AGAIN, RESTARTED_AGAIN]);
    session.read(2);
    let _wav = session.record("rtl-sdr-restart-before");
    session.read(2);
    assert_eq!(session.finish(), IqRecordingSummary::default());
}

#[test]
fn the_next_recording_counts_from_its_own_first_block() {
    let mut session = Session::playing(&[STEADY, RESTARTED, RESTARTED_AGAIN, RESTARTED_AGAIN]);
    let first = session.record("rtl-sdr-first");
    session.read(2);
    assert_eq!(session.finish(), with_possible_gaps(1));
    drop(first);
    let _second = session.record("rtl-sdr-second");
    session.read(2);
    assert_eq!(session.finish(), IqRecordingSummary::default());
}

/// A recording that a write error ended names the error first, as one
/// with counted loss does.
#[test]
fn a_write_error_is_named_before_the_possible_gaps() {
    const WRITE_ERROR: &str = "IQ recording stopped: disk full";
    let summary = IqRecordingSummary {
        write_error: Some(WRITE_ERROR.into()),
        ..with_possible_gaps(2)
    };
    assert_eq!(
        summary.warning().as_deref(),
        Some("IQ recording stopped: disk full. The receiver reported 2 possible gaps")
    );
}

/// A count of lost pairs says more than a possible gap does. Its text
/// does not change.
#[test]
fn counted_loss_keeps_its_own_warning() {
    let lost = crate::messages::IqLoss {
        driver: 123,
        bridge: 5,
    };
    let counted = IqRecordingSummary {
        lost,
        ..Default::default()
    };
    let text = "IQ recording has gaps. Reported IQ pair losses — driver 123, queue 5";
    assert_eq!(counted.warning().as_deref(), Some(text));
    let both = IqRecordingSummary {
        lost,
        ..with_possible_gaps(2)
    };
    assert_eq!(both.warning().as_deref(), Some(text));
}
