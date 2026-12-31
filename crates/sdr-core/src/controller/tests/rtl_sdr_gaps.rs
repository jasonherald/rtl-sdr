//! An IQ recording from a receiver that cannot count what it lost (#1215).
//! The local RTL-SDR knows only that its stream may have a gap: its
//! continuity marker changes. Real controller commands and a real WAV,
//! with a test receiver. No test claims a USB device.
use super::*;
use crate::messages::IqRecordingSummary;
use sdr_types::SourceError;
use sdr_types::log_capture::{LogLine, capture};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// What the read of a block does to the receiver's marker: nothing, or
/// the step that the RTL-SDR source takes at the first read of a transfer
/// that follows a full ring or a USB retry.
const CONTINUES: u64 = 0;
const AFTER_GAP: u64 = 1;

const RATE_HZ: u32 = 2_400_000;
/// IQ pairs in each block that the test receiver delivers.
const BLOCK_PAIRS: usize = 256;
/// A WAV's header, and one block of pairs of two 32-bit floats.
const WAV_HEADER_BYTES: u64 = 44;
const BLOCK_BYTES: u64 = BLOCK_PAIRS as u64 * 8;

const WRITE_FAILED: &str = "IQ recording write failed";

/// Counts no loss and has a continuity marker, as the local RTL-SDR does.
struct Receiver {
    /// One entry for each block still to deliver: the step that its read
    /// adds to the marker.
    blocks: VecDeque<u64>,
    /// The test holds the marker too, and steps it outside any read, as a
    /// restart of the USB reader does.
    marker: Arc<AtomicU64>,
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
        f64::from(RATE_HZ)
    }
    fn sample_rates(&self) -> &[f64] {
        &[]
    }
    fn set_sample_rate(&mut self, _: f64) -> Result<(), SourceError> {
        Ok(())
    }
    fn read_segment(&self) -> Option<u64> {
        Some(self.marker.load(Ordering::Relaxed))
    }
    fn read_samples(
        &mut self,
        out: &mut [Complex],
        _: Duration,
    ) -> Result<ReadOutcome, SourceError> {
        let Some(step) = self.blocks.pop_front() else {
            return Ok(ReadOutcome::Idle);
        };
        self.marker.fetch_add(step, Ordering::Relaxed);
        out[..BLOCK_PAIRS].fill(Complex::new(0.25, -0.25));
        Ok(ReadOutcome::from_count(BLOCK_PAIRS))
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
    marker: Arc<AtomicU64>,
}

impl Session {
    /// The receiver will deliver one block for each of `steps`.
    fn playing(steps: &[u64]) -> Self {
        let (tx, rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        let marker = Arc::new(AtomicU64::new(0));
        state.source_type = SourceType::RtlSdr;
        state.running = true;
        state.source = Some(Box::new(Receiver {
            blocks: steps.iter().copied().collect(),
            marker: marker.clone(),
        }));
        state.iq_loss.open(state.source_id, &tx, (state.clock)());
        let fft = SharedFftBuffer::new(state.frontend.fft_size());
        let _ = drain(&rx);
        Self {
            state,
            tx,
            rx,
            fft,
            marker,
        }
    }

    /// Reads `count` blocks, which an open WAV receives.
    fn read(&mut self, count: usize) {
        for _ in 0..count {
            process_iq_block(&mut self.state, &self.tx, &self.fft);
        }
    }

    /// The USB reader starts again: the marker changes with no read.
    fn restart_reader(&self) {
        self.marker.fetch_add(1, Ordering::Relaxed);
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

    /// Closes the WAV if it is still open, and returns its one summary.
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

/// The blocks that the closed `wav` holds.
fn blocks_in(wav: &recording_acars::TempWav) -> u64 {
    let data = wav.path().metadata().unwrap().len() - WAV_HEADER_BYTES;
    assert_eq!(data % BLOCK_BYTES, 0, "whole blocks");
    data / BLOCK_BYTES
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
    let mut session = Session::playing(&[CONTINUES; 3]);
    let wav = session.record("rtl-sdr-restart");
    session.read(1);
    session.restart_reader();
    session.read(2);
    let summary = session.finish();
    assert_eq!(summary, with_possible_gaps(1));
    assert_eq!(
        summary.warning().as_deref(),
        Some("IQ recording may have gaps. The receiver reported 1 possible gap")
    );
    assert_eq!(blocks_in(&wav), 3);
}

#[test]
fn rtl_sdr_recording_without_a_restart_does_not_warn() {
    let mut session = Session::playing(&[CONTINUES; 3]);
    let wav = session.record("rtl-sdr-steady");
    session.read(3);
    let summary = session.finish();
    assert_eq!(summary, IqRecordingSummary::default());
    assert!(summary.warning().is_none());
    assert_eq!(blocks_in(&wav), 3);
}

/// A full ring or a USB retry shows at the read of the next transfer.
#[test]
fn each_possible_gap_between_two_recorded_blocks_is_counted() {
    let mut session = Session::playing(&[CONTINUES, AFTER_GAP, CONTINUES, AFTER_GAP]);
    let wav = session.record("rtl-sdr-two-gaps");
    session.read(4);
    let summary = session.finish();
    assert_eq!(summary, with_possible_gaps(2));
    assert_eq!(
        summary.warning().as_deref(),
        Some("IQ recording may have gaps. The receiver reported 2 possible gaps")
    );
    assert_eq!(blocks_in(&wav), 4);
}

/// A gap before the first sample of a WAV is not in it, whether it came
/// before the WAV opened or between the opening and the first block.
#[test]
fn a_possible_gap_before_the_first_recorded_block_is_not_the_recordings() {
    let mut session = Session::playing(&[CONTINUES, AFTER_GAP, CONTINUES, CONTINUES]);
    session.read(2);
    let wav = session.record("rtl-sdr-gap-before");
    session.restart_reader();
    session.read(2);
    assert_eq!(session.finish(), IqRecordingSummary::default());
    assert_eq!(blocks_in(&wav), 2);
}

/// The first block of the second WAV follows a gap. It is not compared
/// with the last block of the first.
#[test]
fn the_next_recording_counts_from_its_own_first_block() {
    let mut session = Session::playing(&[CONTINUES, AFTER_GAP, AFTER_GAP, CONTINUES]);
    let first = session.record("rtl-sdr-first");
    session.read(2);
    assert_eq!(session.finish(), with_possible_gaps(1));
    assert_eq!(blocks_in(&first), 2);
    let second = session.record("rtl-sdr-second");
    session.read(2);
    assert_eq!(session.finish(), IqRecordingSummary::default());
    assert_eq!(blocks_in(&second), 2);
}

/// The lines of `lines` about the recording, each as its level, message
/// and fields. The test engine has no audio device, and its log says so.
fn about_the_recording(lines: Vec<LogLine>) -> Vec<String> {
    let about = |line: &LogLine| line.message.contains("IQ recording");
    let text = |line: LogLine| {
        let fields = line
            .fields
            .iter()
            .map(|(name, value)| format!(" {name}={value}"));
        format!(
            "{} {}{}",
            line.level,
            line.message,
            fields.collect::<String>()
        )
    };
    lines.into_iter().filter(about).map(text).collect()
}

/// A reader that stays behind gets a possible gap with every transfer.
/// The log has the first one when it occurs, and the total when the WAV
/// closes.
#[test]
fn a_recordings_possible_gaps_are_logged_once_and_then_as_a_total() {
    /// The first block of a WAV and the one after its first possible gap.
    const TO_THE_FIRST_GAP: usize = 2;
    const LATER: usize = 3;
    /// Each block after the first follows a gap.
    const GAPS: u64 = 4;
    let mut session = Session::playing(&[AFTER_GAP; TO_THE_FIRST_GAP + LATER]);
    let _wav = session.record("rtl-sdr-logged-gaps");

    let ((), at_the_first) = capture("warn", || session.read(TO_THE_FIRST_GAP));
    assert_eq!(
        about_the_recording(at_the_first),
        ["WARN the receiver's stream may have a gap in the open IQ recording"]
    );
    let ((), after_it) = capture("warn", || session.read(LATER));
    let after_it = about_the_recording(after_it);
    assert!(after_it.is_empty(), "{after_it:?}");
    let (summary, at_the_close) = capture("warn", || session.finish());
    assert_eq!(summary, with_possible_gaps(GAPS));
    assert_eq!(
        about_the_recording(at_the_close),
        ["WARN IQ recording closed with possible gaps possible_gaps=4"]
    );
}

#[test]
fn a_recording_without_a_possible_gap_logs_no_warning() {
    const BLOCKS: usize = 3;
    let mut session = Session::playing(&[CONTINUES; BLOCKS]);
    let _wav = session.record("rtl-sdr-logged-steady");
    let (summary, lines) = capture("warn", || {
        session.read(BLOCKS);
        session.finish()
    });
    assert_eq!(summary, IqRecordingSummary::default());
    let lines = about_the_recording(lines);
    assert!(lines.is_empty(), "{lines:?}");
}

/// Every write that reaches this device fails with "no space left".
#[cfg(target_os = "linux")]
const ALWAYS_FULL_DEVICE: &str = "/dev/full";

/// The write that the disk refuses ends the recording. Its block is not
/// in the WAV, so a gap before that block is not the recording's either.
#[cfg(target_os = "linux")]
#[test]
fn a_refused_write_reports_the_possible_gaps_of_the_blocks_before_it() {
    /// More blocks than the writer buffers before it reaches the device.
    const BLOCKS: usize = 64;
    /// Two blocks have one place between them where a gap can be.
    const FEWEST_HELD: u64 = 2;
    let mut session = Session::playing(&[AFTER_GAP; BLOCKS]);
    let device = std::path::Path::new(ALWAYS_FULL_DEVICE);
    session.state.iq_loss.begin(None);
    session.state.recording.iq_writer = Some(WavWriter::new(device, RATE_HZ, IQ_CHANNELS).unwrap());

    let mut held = 0;
    session.read(1);
    while session.state.recording.iq_writer.is_some() {
        held += 1;
        session.read(1);
    }

    assert!(held >= FEWEST_HELD, "the writer held {held} blocks");
    // Each block came after a gap, and the first has no block before it.
    let expected = IqRecordingSummary {
        possible_gaps: held - 1,
        write_error: Some(WRITE_FAILED.into()),
        ..Default::default()
    };
    assert_eq!(session.finish(), expected);
}

/// A recording that a write error ended names the error first, as one
/// with counted loss does.
#[test]
fn a_write_error_is_named_before_the_possible_gaps() {
    let summary = IqRecordingSummary {
        write_error: Some(WRITE_FAILED.into()),
        ..with_possible_gaps(2)
    };
    assert_eq!(
        summary.warning().as_deref(),
        Some("IQ recording write failed. The receiver reported 2 possible gaps")
    );
}

/// A count of lost pairs says more than a possible gap does. Its text
/// does not change, and the possible gaps follow it. No receiver reports
/// both today.
#[test]
fn counted_loss_is_named_before_the_possible_gaps() {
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
    assert_eq!(
        both.warning().as_deref(),
        Some(
            "IQ recording has gaps. Reported IQ pair losses — driver 123, queue 5. \
             The receiver also reported 2 possible gaps"
        )
    );
    let ended_by_an_error = IqRecordingSummary {
        write_error: Some(WRITE_FAILED.into()),
        ..both
    };
    assert_eq!(
        ended_by_an_error.warning().as_deref(),
        Some(
            "IQ recording write failed. Reported IQ pair losses — driver 123, queue 5. \
             The receiver also reported 2 possible gaps"
        )
    );
}

/// A write error with nothing else to report is the whole warning.
#[test]
fn a_write_error_alone_is_the_warning() {
    let summary = IqRecordingSummary {
        write_error: Some(WRITE_FAILED.into()),
        ..Default::default()
    };
    assert_eq!(summary.warning().as_deref(), Some(WRITE_FAILED));
}
