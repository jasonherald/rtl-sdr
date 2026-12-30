//! Invert IQ moves a signal to the other side of the centre in the
//! spectrum and in the receiver alike, and never in a recording (#1070).
use super::*;
use crate::controller::tests::recording_acars::temp_wav;
use crate::fft_buffer::FftGeometry;

/// Bins from the centre to the tone. At the default rate and FFT size this
/// is 250 kHz: far outside the channel of a VFO on the other side.
const TONE_BIN: i32 = 256;
/// Length of the header in front of a recording's samples.
const WAV_HEADER_BYTES: usize = 44;
/// The amplitude of a full-scale tone that passed the channel filter, and
/// of one that did not.
const RECEIVED: f32 = 0.9;
const REJECTED: f32 = 0.1;

/// One block with a tone above the centre, in whole FFT frames.
fn tone() -> Vec<Complex> {
    let step = std::f32::consts::TAU / DEFAULT_FFT_SIZE as f32;
    (0..IQ_READ_PAIRS)
        .map(|i| {
            let phase = (i * TONE_BIN.unsigned_abs() as usize) % DEFAULT_FFT_SIZE;
            let (sin, cos) = (step * phase as f32).sin_cos();
            Complex::new(cos, sin)
        })
        .collect()
}

/// Run one block of the tone through the controller. Returns the strongest
/// bin of the published frame, counted from the centre, and its geometry.
fn read_tone(state: &mut DspState, tx: &mpsc::Sender<DspToUi>) -> (i32, FftGeometry) {
    let fft = SharedFftBuffer::new(DEFAULT_FFT_SIZE);
    // `RecordingSource` reports a full read and leaves the buffer alone.
    state.bufs.iq = tone();
    state.source = Some(Box::new(RecordingSource {
        next_read: Some(Ok(ReadOutcome::from_count(IQ_READ_PAIRS))),
        ..Default::default()
    }));
    state.frontend.reset_fft_accumulation();
    process_iq_block(state, tx, &fft);
    let mut frame = None;
    fft.take_with_geometry(|bins, geometry| {
        let peak = (0..bins.len()).max_by(|&a, &b| bins[a].total_cmp(&bins[b]));
        let bin = |index: usize| i32::try_from(index).expect("a small frame");
        let from_center = bin(peak.expect("a frame has bins")) - bin(bins.len() / 2);
        frame = Some((from_center, geometry));
    });
    frame.expect("a block of eight frames publishes one")
}

/// The level in the channel of a VFO on this bin, from the middle of the
/// block: past the filter's start-up.
fn level_at(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, bin: i32) -> f32 {
    let hz_per_bin = state.frontend.sample_rate() / DEFAULT_FFT_SIZE as f64;
    let offset = f64::from(bin) * hz_per_bin;
    handle_command(state, tx, UiToDsp::SetVfoOffset(offset));
    assert_eq!(state.channel.vfo_offset, offset);
    read_tone(state, tx);
    let output = &state.channel.vfo_buf;
    let last = output.iter().rposition(|s| *s != Complex::default());
    let sample = output[last.expect("the VFO wrote samples") / 2];
    sample.re.hypot(sample.im)
}

/// What a click on the drawn signal tunes: the bin's offset from the
/// centre, sent as it is. It must be the signal, and its mirror must not.
#[test]
fn a_vfo_on_the_drawn_peak_receives_the_signal_with_either_inversion() {
    let (mut state, tx, _rx) = playing();
    state.frontend.set_decimation(1).unwrap();
    rebuild_vfo(&mut state).unwrap();
    for (invert, drawn) in [(false, TONE_BIN), (true, -TONE_BIN), (false, TONE_BIN)] {
        handle_command(&mut state, &tx, UiToDsp::SetIqInversion(invert));
        let (peak, _) = read_tone(&mut state, &tx);
        assert_eq!(peak, drawn, "inverted: {invert}");
        assert!(level_at(&mut state, &tx, peak) > RECEIVED);
        assert!(level_at(&mut state, &tx, -peak) < REJECTED);
    }
}

fn inversions(rx: &mpsc::Receiver<DspToUi>) -> Vec<bool> {
    rx.try_iter()
        .filter_map(|event| match event {
            DspToUi::IqInversionApplied(on) => Some(on),
            _ => None,
        })
        .collect()
}

/// The UI takes only frames with the inversion it was told, so the two
/// have to say the same, after a change while playing as well.
#[test]
fn the_ui_is_told_the_inversion_that_the_frames_carry() {
    let (mut state, tx, rx) = playing();
    for invert in [true, false] {
        handle_command(&mut state, &tx, UiToDsp::SetIqInversion(invert));
        let (_, geometry) = read_tone(&mut state, &tx);
        assert_eq!(geometry.iq_inverted, invert);
        assert_eq!(inversions(&rx), [invert]);
    }
}

/// The saved setting arrives before the first Play, which builds a new
/// front end for the receiver's rate.
#[test]
fn play_keeps_an_inversion_that_was_set_while_stopped() {
    let (tx, _rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_factory = Some(|_| Box::new(RecordingSource::default()));
    handle_command(&mut state, &tx, UiToDsp::SetIqInversion(true));
    handle_command(&mut state, &tx, UiToDsp::Start);
    assert!(state.running);
    let (peak, geometry) = read_tone(&mut state, &tx);
    assert_eq!(peak, -TONE_BIN);
    assert!(geometry.iq_inverted);
}

/// A recording is made of the samples as the source delivered them.
#[test]
fn an_iq_recording_holds_the_samples_as_received_with_inversion_on() {
    let (mut state, tx, _rx) = playing();
    let wav = temp_wav("inverted-iq");
    state.recording.iq_writer = Some(WavWriter::new(&wav.path(), 2_000_000, IQ_CHANNELS).unwrap());
    handle_command(&mut state, &tx, UiToDsp::SetIqInversion(true));
    read_tone(&mut state, &tx);
    state.recording.iq_writer = None;
    let samples: Vec<u8> = tone()
        .iter()
        .flat_map(|s| [s.re.to_le_bytes(), s.im.to_le_bytes()].concat())
        .collect();
    let file = std::fs::read(wav.path()).unwrap();
    assert!(file[WAV_HEADER_BYTES..] == samples);
}
