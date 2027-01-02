use super::*;

use sdr_radio::demod::WefaxDemodulator;

const WEFAX_TEST_INPUT_RATE_HZ: f64 = WefaxDemodulator::SAMPLE_RATE_HZ as f64;

/// One block's worth of silent IQ samples — enough for the WEFAX AF
/// chain to produce a non-empty audio block without needing a real
/// phasing/subcarrier tone (line assembly + sync-lock behavior is
/// covered by `sdr_dsp::wefax`'s own fixture-based tests).
const SILENT_IQ_BLOCK_LEN: usize = WefaxDemodulator::SAMPLE_RATE_HZ as usize / 10;

/// Build a `DspState` switched into WEFAX mode with a matching input
/// rate, ready to drive `state.radio.process`.
fn wefax_test_state() -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (dsp_tx, dsp_rx) = mpsc::channel::<DspToUi>();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    state.radio.set_mode(sdr_types::DemodMode::Wefax).unwrap();
    state
        .radio
        .set_input_sample_rate(WEFAX_TEST_INPUT_RATE_HZ)
        .unwrap();
    (state, dsp_tx, dsp_rx)
}

/// Push one block of silent IQ through `radio.process`, mirroring
/// `process_iq_block`'s setup, and return the produced audio-sample
/// count for `wefax_decode_tap`.
fn drive_silent_audio_block(state: &mut DspState) -> usize {
    let iq_input = vec![Complex::default(); SILENT_IQ_BLOCK_LEN];
    let max_out = state.radio.max_output_samples(iq_input.len());
    state.bufs.audio.resize(max_out, Stereo::default());
    state
        .radio
        .process(&iq_input, &mut state.bufs.audio)
        .unwrap()
}

#[test]
fn wefax_center_carrier_never_signals_a_fax_to_auto_catch() {
    let (mut state, tx, rx) = wefax_test_state();
    // At the published frequency a fixed IQ phasor becomes a 1900 Hz tone.
    let iq = vec![Complex::new(0.5, 0.0); SILENT_IQ_BLOCK_LEN];
    let max_out = state.radio.max_output_samples(iq.len());
    state.bufs.audio.resize(max_out, Stereo::default());
    for _ in 0..20 {
        let count = state.radio.process(&iq, &mut state.bufs.audio).unwrap();
        wefax_decode_tap(&mut state, &tx, count);
    }
    assert!(state.wefax.mono_buf.iter().any(|s| s.abs() > 0.01));
    assert_eq!(state.wefax.presence_last, Some(false));
    assert!(
        !rx.try_iter()
            .any(|m| matches!(m, DspToUi::WefaxPresence(true)))
    );
}

/// One 120-lpm phasing line at the demodulator's IF. The
/// published center maps to 1900 Hz, so ±400 Hz selects white and black.
/// Both segments contain an integral number of cycles for seamless replay.
fn phasing_source(path: &std::path::Path) -> sdr_source_file::FileSource {
    const RATE: u32 = WefaxDemodulator::SAMPLE_RATE_HZ;
    const PERIOD: u32 = RATE / 400;
    const LINE: u32 = RATE / 2;
    let pulse = LINE / 4..LINE / 4 + LINE / 20;
    let samples: Vec<_> = (0..LINE)
        .map(|i| {
            let direction = if pulse.contains(&i) { 1.0 } else { -1.0 };
            let angle =
                direction * std::f64::consts::TAU * f64::from(i % PERIOD) / f64::from(PERIOD);
            #[allow(clippy::cast_possible_truncation)]
            Complex::new(angle.cos() as f32, angle.sin() as f32)
        })
        .collect();
    let mut writer = WavWriter::new(path, RATE, IQ_CHANNELS).unwrap();
    for _ in 0..16 {
        writer.write_iq(&samples).unwrap();
    }
    drop(writer);
    let mut source = sdr_source_file::FileSource::new(path);
    source.set_looping(false);
    source.start().unwrap();
    source
}

fn set_up_phasing_replay(state: &mut DspState, path: &std::path::Path) {
    state.source = Some(Box::new(phasing_source(path)));
    state.source_type = SourceType::File;
    state.running = true;
    state.sink.offline = true;
    state.frontend = IqFrontend::new(
        WEFAX_TEST_INPUT_RATE_HZ,
        1,
        DEFAULT_FFT_SIZE,
        FftWindow::Nuttall,
        false,
    )
    .unwrap();
    state.bufs.iq.truncate(SILENT_IQ_BLOCK_LEN);
}

fn check_live_rows(events: &[DspToUi], chart: &sdr_radio::wefax_image::WefaxSnapshot) {
    assert!(
        events
            .iter()
            .any(|m| matches!(m, DspToUi::WefaxPresence(true))),
        "the auto-catcher must see the phasing signal"
    );
    assert!(
        events
            .iter()
            .any(|m| matches!(m, DspToUi::WefaxState(WefaxState::Imaging)))
    );
    let rows: Vec<_> = events
        .iter()
        .filter_map(|m| match m {
            DspToUi::WefaxLineDecoded(row) => Some(*row),
            _ => None,
        })
        .collect();
    assert_eq!(rows, (0..chart.height).collect::<Vec<_>>());
    assert!(chart.pixels.iter().any(|&v| v < 60));
    assert!(chart.pixels.iter().any(|&v| v > 200));
}

#[test]
fn wefax_iq_replay_emits_live_rows_then_one_complete_chart() {
    let (mut state, tx, rx) = wefax_test_state();
    let dir = tempfile::tempdir().unwrap();
    set_up_phasing_replay(&mut state, &dir.path().join("phasing.wav"));
    let fft = SharedFftBuffer::new(DEFAULT_FFT_SIZE);
    let image = sdr_radio::wefax_image::WefaxImage::new();
    handle_command(&mut state, &tx, UiToDsp::SetWefaxImage(image.handle()));
    // Fourteen lines allow time for the demodulator to settle and lock.
    for _ in 0..70 {
        process_iq_block(&mut state, &tx, &fft);
    }
    let events = drain(&rx);
    assert!(state.running);
    let rows = events
        .iter()
        .filter(|m| matches!(m, DspToUi::WefaxLineDecoded(_)));
    assert_eq!(state.wefax.lines, rows.count() as u64);
    assert!(state.wefax.lines > 0);
    assert!(
        !events
            .iter()
            .any(|m| matches!(m, DspToUi::WefaxImageComplete(_))),
        "the chart must remain open until the presence gap"
    );
    let chart = image
        .handle()
        .snapshot()
        .expect("phasing lock produced image rows");
    check_live_rows(&events, &chart);
    // Advance the detector's gap timer without replaying two minutes
    // of silence. The ordinary controller loop must consume the edge.
    state
        .wefax
        .decoder
        .as_mut()
        .unwrap()
        .observe_presence(false, 120 * 48_000);
    process_iq_block(&mut state, &tx, &fft);
    process_iq_block(&mut state, &tx, &fft);
    assert!(image.handle().snapshot().is_none());
    assert!(image.has_unsaved_chart(), "queued completion protects Quit");
    let done: Vec<_> = rx
        .try_iter()
        .filter(|m| matches!(m, DspToUi::WefaxImageComplete(_)))
        .collect();
    assert!(
        matches!(done.as_slice(), [DspToUi::WefaxImageComplete(saved)]
        if (saved.width, saved.height, &saved.pixels) == (chart.width, chart.height, &chart.pixels))
    );
    assert_eq!(state.wefax.charts, 1);
    drop(done);
    assert!(!image.has_unsaved_chart());
}

/// The decode tap must lazily construct the decoder and run cleanly
/// even with no `WefaxImageHandle` wired — the handle-dependent line
/// writes / chart-complete sends are silently skipped, mirroring the
/// SSTV / LRPT contract. Per issue #877.
#[test]
fn wefax_decode_tap_lazy_inits_decoder_without_an_image_handle() {
    let (mut state, dsp_tx, dsp_rx) = wefax_test_state();
    let audio_count = drive_silent_audio_block(&mut state);
    assert!(
        audio_count > 0,
        "test premise: WEFAX demod must produce audio"
    );
    assert!(state.wefax.image.is_none());

    wefax_decode_tap(&mut state, &dsp_tx, audio_count);

    assert!(
        state.wefax.decoder.is_some(),
        "tap must lazy-init the decoder even with no image handle wired"
    );
    assert!(
        state.wefax.init_failed_at_rate.is_none(),
        "a valid audio rate must not be cached as a failure"
    );
    // No panic with a `None` handle is the assertion here; draining
    // just confirms the channel wasn't poisoned by a bad send.
    let _ = drain(&dsp_rx);
}

/// `UiToDsp::SetWefaxImage` / `ClearWefaxImage` must wire and drop
/// `state.wefax.image` — the Task 11 replacement for the Task 10
/// no-op arm. Mirrors the SSTV round trip.
#[test]
fn set_and_clear_wefax_image_round_trips_through_handle_command() {
    let (mut state, dsp_tx, _dsp_rx) = wefax_test_state();
    let image = sdr_radio::wefax_image::WefaxImage::new();

    handle_command(&mut state, &dsp_tx, UiToDsp::SetWefaxImage(image.handle()));
    assert!(
        state.wefax.image.is_some(),
        "SetWefaxImage must wire the handle"
    );

    handle_command(&mut state, &dsp_tx, UiToDsp::ClearWefaxImage);
    assert!(
        state.wefax.image.is_none(),
        "ClearWefaxImage must drop the handle"
    );
}

/// Between-pass / session reset must drop the decoder, clear the
/// rate-failure memo and last-seen state, and wipe stale pixels out
/// of the shared image handle without dropping the handle itself.
/// Mirrors `reset_imaging_decoders_clears_lrpt_image_without_a_decoder`.
#[test]
fn reset_imaging_decoders_clears_wefax_state_and_image() {
    const STALE_WIDTH: u32 = 4;
    let (dsp_tx, _dsp_rx) = mpsc::channel::<DspToUi>();
    let mut state = DspState::new(dsp_tx).unwrap();
    let image = sdr_radio::wefax_image::WefaxImage::new();
    let handle = image.handle();
    handle.write_line(0, STALE_WIDTH, &[1, 2, 3, 4]);
    assert!(
        handle.snapshot().is_some(),
        "test premise: a stale row exists"
    );
    state.wefax.image = Some(handle.clone());
    state.wefax.init_failed_at_rate = Some(8_000);
    state.wefax.last_reported = Some(sdr_dsp::wefax::WefaxState::Imaging);

    reset_imaging_decoders(&mut state);

    assert!(state.wefax.decoder.is_none());
    assert!(state.wefax.init_failed_at_rate.is_none());
    assert!(state.wefax.last_reported.is_none());
    assert!(
        handle.snapshot().is_none(),
        "stale pixels survived the between-pass reset"
    );
    assert!(
        state.wefax.image.is_some(),
        "the handle itself must survive the reset — only its pixels are wiped"
    );
}

#[test]
fn wefax_handoff_drops_partial_chart_without_resetting_satellite_decoders() {
    let (mut state, dsp_tx, dsp_rx) = wefax_test_state();
    let image = sdr_radio::wefax_image::WefaxImage::new();
    let handle = image.handle();
    state.wefax.image = Some(handle.clone());
    let count = drive_silent_audio_block(&mut state);
    wefax_decode_tap(&mut state, &dsp_tx, count);
    let _ = drain(&dsp_rx);
    assert!(state.wefax.decoder.is_some() && state.wefax.presence.is_some());
    state.wefax.last_reported = Some(WefaxState::Imaging);
    state.wefax.presence_last = Some(true);
    handle.write_line(0, 4, &[1, 2, 3, 4]);
    state.apt.mono_buf.push(0.5);

    handle_command(&mut state, &dsp_tx, UiToDsp::ResetWefaxDecoder);

    assert!(state.wefax.decoder.is_none() && state.wefax.presence.is_none());
    assert_eq!(state.wefax.last_reported, None);
    assert_eq!(state.wefax.presence_last, None);
    assert!(state.wefax.image.is_some() && handle.snapshot().is_none());
    assert_eq!(state.apt.mono_buf, [0.5]);
    assert!(drain(&dsp_rx).is_empty(), "no partial chart completion");

    let count = drive_silent_audio_block(&mut state);
    wefax_decode_tap(&mut state, &dsp_tx, count);
    let events = drain(&dsp_rx);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DspToUi::WefaxState(WefaxState::Idle)))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DspToUi::WefaxPresence(false)))
    );
}
