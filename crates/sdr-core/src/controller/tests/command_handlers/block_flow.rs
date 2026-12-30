use super::*;
use sdr_scanner::ScannerState;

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
