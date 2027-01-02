use super::*;
use crate::controller::tests::source_lines::{clock, only, wait};
use sdr_scanner::ScannerState;
use sdr_types::log_capture::capture;

mod iq_inversion;

/// Reads that cover the scanner's settle window several times over at
/// every rate these tests run at.
const READS: usize = 32;
/// Output-to-input rate ratio of a VFO whose output cannot fit the
/// buffer the controller sizes for the demodulator.
const OVERSIZED_VFO_RATIO: f64 = 8.0;
/// Channel width of the oversized VFO. Any width inside its input works.
const OVERSIZED_VFO_BANDWIDTH_HZ: f64 = 12_500.0;

/// A scanner that has just retuned to its only channel.
fn retuning() -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source = Some(Box::new(RecordingSource::default()));
    state.running = true;
    let [_, channel] = lrpt_scanner_channels(500);
    handle_command(
        &mut state,
        &tx,
        UiToDsp::UpdateScannerChannels(vec![channel]),
    );
    handle_command(&mut state, &tx, UiToDsp::SetScannerEnabled(true));
    assert_eq!(state.scan.scanner.state(), ScannerState::Retuning);
    (state, tx, rx)
}

/// Run `READS` full blocks of silence through the controller.
fn read_blocks(state: &mut DspState, tx: &mpsc::Sender<DspToUi>) {
    let fft = SharedFftBuffer::new(state.frontend.fft_size());
    let full = state.bufs.iq.len();
    for _ in 0..READS {
        state.source = Some(Box::new(RecordingSource {
            next_read: Some(Ok(ReadOutcome::from_count(full))),
            ..Default::default()
        }));
        process_iq_block(state, tx, &fft);
    }
}

/// The scanner's settle countdown runs on the sample tick at the end of
/// each block.
#[test]
fn a_demodulated_block_feeds_the_scanner_tick() {
    let (mut state, tx, _rx) = retuning();

    read_blocks(&mut state, &tx);

    assert_ne!(state.scan.scanner.state(), ScannerState::Retuning);
}

/// A VFO whose output cannot fit the buffer the controller sizes for it.
fn oversized_vfo(state: &DspState) -> RxVfo {
    let input_rate = state.frontend.effective_sample_rate();
    RxVfo::new(
        input_rate,
        input_rate * OVERSIZED_VFO_RATIO,
        OVERSIZED_VFO_BANDWIDTH_HZ,
        0.0,
    )
    .unwrap()
}

/// A block the VFO could not translate ends there: the scanner must not
/// count it as time spent listening on the channel.
#[test]
fn a_vfo_failure_skips_the_scanner_tick() {
    let (mut state, tx, _rx) = retuning();
    let fft = SharedFftBuffer::new(state.frontend.fft_size());

    for _ in 0..READS {
        // Install the failing VFO before every read, in case the block
        // before it rebuilt the signal path.
        state.channel.vfo = Some(oversized_vfo(&state));
        state.source = Some(Box::new(RecordingSource {
            next_read: Some(Ok(ReadOutcome::from_count(state.bufs.iq.len()))),
            ..Default::default()
        }));
        process_iq_block(&mut state, &tx, &fft);
    }

    assert_eq!(state.scan.scanner.state(), ScannerState::Retuning);
}

/// Blocks come some 20 to 100 times in a second, and the log file has a
/// limit: a line for each would push everything else out of it.
#[test]
fn an_error_in_every_block_has_one_line_in_a_second() {
    type Break = fn(&mut DspState);
    let rows: [(&str, Break); 3] = [
        ("frontend processing error: ", |state| {
            state.bufs.fft.clear();
        }),
        ("VFO processing error: ", |state| {
            state.channel.vfo = Some(oversized_vfo(state));
        }),
        ("scanner sample tick skipped: ", |state| {
            state.sample_rate = 0.0;
        }),
    ];
    for (message, break_it) in rows {
        let (tx, _rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        state.running = true;
        state.clock = clock;
        let mut blocks = || {
            let run = || {
                for _ in 0..READS {
                    break_it(&mut state);
                    read_block(&mut state, &tx);
                }
            };
            let mut lines = capture("warn", run).1;
            lines.retain(|line| line.message.starts_with(message));
            only(lines)
        };
        assert_eq!(blocks().field("suppressed"), Some("0"), "{message}");
        wait(Duration::from_secs(1));
        let told = (READS - 1).to_string();
        assert_eq!(blocks().field("suppressed"), Some(&*told), "{message}");
    }
}
