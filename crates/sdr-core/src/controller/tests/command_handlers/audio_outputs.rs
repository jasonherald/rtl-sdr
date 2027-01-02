//! Demodulated audio on its way out of the block loop: the speech tap and
//! the audio recording, and what each one does when its consumer fails.
use super::*;

mod lost_lines;

/// Blocks to run where one block may not be enough to show the effect.
const BLOCKS: usize = 32;
/// Room for every block these tests run.
const ROOMY_TAP_QUEUE: usize = BLOCKS;
/// A tap whose consumer has fallen one chunk behind.
const FULL_TAP_QUEUE: usize = 1;

/// A running receiver with a speech tap of `queue` chunks.
fn tapped(queue: usize) -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<Vec<f32>>) {
    let (mut state, tx, _rx) = playing();
    let (tap, speech) = mpsc::sync_channel(queue);
    handle_command(&mut state, &tx, UiToDsp::EnableAudioTap(tap));
    (state, tx, speech)
}

#[test]
fn the_audio_tap_receives_a_chunk_of_every_block() {
    let (mut state, tx, speech) = tapped(ROOMY_TAP_QUEUE);

    for _ in 0..BLOCKS {
        read_block(&mut state, &tx);
    }

    let chunks: Vec<Vec<f32>> = speech.try_iter().collect();
    assert_eq!(chunks.len(), BLOCKS);
    assert!(chunks.iter().all(|chunk| !chunk.is_empty()));
}

/// The block loop must never wait for a slow consumer: a block that finds
/// the queue full is dropped, and the tap stays open for the next one.
#[test]
fn a_full_audio_tap_queue_drops_blocks_and_keeps_the_tap_open() {
    let (mut state, tx, speech) = tapped(FULL_TAP_QUEUE);

    for _ in 0..BLOCKS {
        read_block(&mut state, &tx);
    }

    assert_eq!(speech.try_iter().count(), FULL_TAP_QUEUE);
    assert!(state.audio_tap.tx.is_some());
}

#[test]
fn a_dropped_audio_tap_receiver_closes_the_tap() {
    let (mut state, tx, speech) = tapped(ROOMY_TAP_QUEUE);
    drop(speech);

    read_block(&mut state, &tx);

    assert!(state.audio_tap.tx.is_none());
}

/// A device that accepts the open and refuses every write, like a disk
/// that filled up after the recording started.
#[cfg(target_os = "linux")]
const ALWAYS_FULL_DEVICE: &str = "/dev/full";
#[cfg(target_os = "linux")]
const RECORDING_RATE_HZ: u32 = 48_000;
#[cfg(target_os = "linux")]
const RECORDING_CHANNELS: u16 = 2;

/// The recording ends on the first write the disk refuses, and the blocks
/// after it do not report the same failure again.
#[cfg(target_os = "linux")]
#[test]
fn a_refused_audio_recording_write_ends_the_recording_once() {
    let (mut state, tx, rx) = playing();
    state.recording.audio_writer = Some(
        WavWriter::new(
            std::path::Path::new(ALWAYS_FULL_DEVICE),
            RECORDING_RATE_HZ,
            RECORDING_CHANNELS,
        )
        .unwrap(),
    );

    for _ in 0..BLOCKS {
        read_block(&mut state, &tx);
    }

    let events = drain(&rx);
    let stopped = events
        .iter()
        .filter(|event| matches!(event, DspToUi::AudioRecordingStopped))
        .count();
    let failures = events
        .iter()
        .filter(|event| matches!(event, DspToUi::Error(m) if m == "Audio recording write failed"))
        .count();
    assert!(state.recording.audio_writer.is_none());
    assert_eq!((stopped, failures), (1, 1), "{events:?}");
}
