use super::*;

#[test]
fn lrpt_locked_filter_preserves_a_tone_near_the_passband_edge() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    rebuild_vfo(&mut state).unwrap();
    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetDemodMode(sdr_types::DemodMode::Lrpt),
    );
    for bw in [108_000.0, 72_000.0] {
        handle_command(&mut state, &tx, UiToDsp::SetBandwidth(bw));
        assert!((state.channel.bandwidth - 144_000.0).abs() < f64::EPSILON);
    }
    let echoes: Vec<_> = rx
        .try_iter()
        .filter_map(|msg| match msg {
            DspToUi::BandwidthChanged(bw) => Some(bw),
            _ => None,
        })
        .collect();
    assert_eq!(echoes, [144_000.0; 3]);

    // A 72 kHz filter would attenuate this tone by over 100 dB.
    let rate = state.frontend.effective_sample_rate();
    let tone: Vec<_> = (0..16_384)
        .map(|i| {
            let phase = f64::from(i) * std::f64::consts::TAU * 50_000.0 / rate;
            #[allow(clippy::cast_possible_truncation)]
            Complex::new(phase.cos() as f32, phase.sin() as f32)
        })
        .collect();
    let mut output = vec![Complex::default(); tone.len()];
    let n = state
        .channel
        .vfo
        .as_mut()
        .unwrap()
        .process(&tone, &mut output)
        .unwrap();
    assert!(n > 0);
    assert!(
        output[n / 2..n]
            .iter()
            .all(|sample| sample.amplitude() > 0.9)
    );
}

#[test]
fn lrpt_scanner_obeys_fixed_bandwidth_and_nfm_stays_adjustable() {
    let (tx, _) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    for bandwidth in [72_000.0, 108_000.0] {
        let hop = sdr_scanner::ScannerCommand::Retune {
            freq_hz: 137_900_000,
            demod_mode: sdr_types::DemodMode::Lrpt,
            bandwidth,
            ctcss: None,
            voice_squelch: None,
        };
        apply_scanner_commands(&mut state, &tx, vec![hop]);
        assert!((state.channel.bandwidth - 144_000.0).abs() < f64::EPSILON);
    }
    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetDemodMode(sdr_types::DemodMode::Nfm),
    );
    handle_command(&mut state, &tx, UiToDsp::SetBandwidth(12_000.0));
    assert!((state.channel.bandwidth - 12_000.0).abs() < f64::EPSILON);
}

#[test]
fn lrpt_manual_start_uses_differential_oqpsk_without_a_scheduled_pass() {
    let (tx, _) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetDemodMode(sdr_types::DemodMode::Lrpt),
    );
    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetLrptImage(sdr_radio::lrpt_image::LrptImage::new()),
    );
    lrpt_decode_tap(
        &mut state.lrpt.decoder,
        state.lrpt.image.as_ref(),
        &[Complex::default(); 256],
        &mut state.lrpt.init_failed,
        state.lrpt.downlink,
    );
    assert_eq!(
        state.lrpt.decoder.as_ref().map(LrptDecoder::downlink),
        Some(LrptDownlink::new(sdr_dsp::lrpt::LrptMode::Oqpsk, true))
    );
}

/// #700 — the shared LRPT canvas must be cleared between passes even
/// when no decoder is alive to do it as a side effect (e.g. after a
/// modulation change dropped it), or pass 2 composites onto pass 1.
/// #725 (Codacy on PR #802) — the harvest holds back the
/// in-progress row group; a modulation change drops the decoder,
/// so the pending group must be flushed to the shared image first.
#[test]
fn lrpt_modulation_change_flushes_the_pending_row_group() {
    use sdr_dsp::lrpt::LrptMode;
    use sdr_radio::lrpt_decoder::LrptDecoder;
    const APID: u16 = 64;
    /// One JPEG MCU is 8 × 8 px; a row group is `MCU_SIDE` lines.
    const MCU_SIDE: usize = 8;
    let (dsp_tx, _dsp_rx) = mpsc::channel::<DspToUi>();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    let image = sdr_radio::lrpt_image::LrptImage::new();
    let mut decoder =
        LrptDecoder::new(image.clone(), LrptDownlink::new(LrptMode::Oqpsk, false)).unwrap();
    decoder
        .assembler_mut()
        .place_mcu(APID, 0, 0, &[[200_u8; MCU_SIDE]; MCU_SIDE]);
    state.lrpt.downlink = LrptDownlink::new(LrptMode::Oqpsk, false);
    state.lrpt.image = Some(image.clone());
    state.lrpt.decoder = Some(decoder);
    assert!(
        image.snapshot_channel(APID).is_none(),
        "held back until flushed"
    );

    handle_command(
        &mut state,
        &dsp_tx,
        UiToDsp::SetLrptDownlink(LrptDownlink::new(LrptMode::Qpsk, false)),
    );

    assert!(state.lrpt.decoder.is_none(), "decoder dropped for re-init");
    let snap = image.snapshot_channel(APID).expect("pending group flushed");
    assert_eq!(snap.lines, MCU_SIDE);
}

/// The lazy-init path builds the decoder with the profile the
/// controller was told about — modulation and precoding — and a
/// later chunk reuses that decoder (#730).
#[test]
fn lrpt_decode_tap_lazily_builds_the_decoder_with_the_profile() {
    use sdr_dsp::lrpt::LrptMode;
    let image = sdr_radio::lrpt_image::LrptImage::new();
    let mut slot: Option<LrptDecoder> = None;
    let mut init_failed = false;
    let profile = LrptDownlink::new(LrptMode::Oqpsk, true);
    let zeros = vec![Complex::default(); 256];
    lrpt_decode_tap(&mut slot, Some(&image), &zeros, &mut init_failed, profile);
    assert!(!init_failed);
    assert_eq!(slot.as_ref().map(LrptDecoder::downlink), Some(profile));
    // A populated slot is reused, not rebuilt.
    lrpt_decode_tap(&mut slot, Some(&image), &zeros, &mut init_failed, profile);
    assert!(!init_failed);
    assert_eq!(slot.as_ref().map(LrptDecoder::downlink), Some(profile));
    // No image handle → no decoder is built.
    let mut no_image: Option<LrptDecoder> = None;
    lrpt_decode_tap(&mut no_image, None, &zeros, &mut init_failed, profile);
    assert!(no_image.is_none());
}

#[test]
fn lrpt_scheduled_los_flushes_final_rows_once_before_reset() {
    const MCU_SIDE: usize = 8;
    const MCUS_PER_LINE: usize = 196;
    const GROUPS: usize = 2;
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    let live = sdr_radio::lrpt_image::LrptImage::new();
    let mut decoder = LrptDecoder::new(live.clone(), state.lrpt.downlink).unwrap();
    for id in [64, 65, 68] {
        for row in 0..GROUPS {
            for col in 0..MCUS_PER_LINE {
                decoder
                    .assembler_mut()
                    .place_mcu(id, row, col, &[[200; MCU_SIDE]; MCU_SIDE]);
            }
        }
    }
    decoder.process(&[]);
    assert_eq!(
        live.snapshot_channel(64).unwrap().lines,
        (GROUPS - 1) * MCU_SIDE
    );
    state.lrpt.image = Some(live.clone());
    state.lrpt.decoder = Some(decoder);
    handle_command(&mut state, &tx, UiToDsp::FinalizeLrptPass);
    handle_command(&mut state, &tx, UiToDsp::ResetImagingDecoders);
    let pass = rx
        .try_iter()
        .find_map(|event| match event {
            DspToUi::LrptPassFinalized(image) => image,
            _ => None,
        })
        .expect("expected a detached pass");
    for id in [64, 65, 68] {
        let channel = pass.snapshot_channel(id).unwrap();
        assert_eq!(channel.lines, GROUPS * MCU_SIDE);
        assert!(channel.pixels.iter().all(|&p| p == 200));
    }
    assert_eq!(live.channel_apids(), [] as [u16; 0]);
    handle_command(&mut state, &tx, UiToDsp::FinalizeLrptPass);
    assert!(matches!(
        rx.try_recv(),
        Ok(DspToUi::LrptPassFinalized(None))
    ));
}

/// AOS ordering: `SetLrptDownlink` flushes the old decoder's
/// held-back row group into the shared image, then
/// `BeginLrptPass` wipes the canvas — in that order on
/// the DSP queue, so the previous pass's tail cannot survive onto
/// the new pass (CR on PR #806).
#[test]
fn lrpt_profile_change_then_clear_leaves_an_empty_canvas() {
    use sdr_dsp::lrpt::LrptMode;
    /// One JPEG MCU is 8 × 8 px (sdr-core has no `sdr_lrpt` dep).
    const MCU_SIDE: usize = 8;
    const APID: u16 = 64;
    let (dsp_tx, _dsp_rx) = mpsc::channel::<DspToUi>();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    let image = sdr_radio::lrpt_image::LrptImage::new();
    let mut decoder =
        LrptDecoder::new(image.clone(), LrptDownlink::new(LrptMode::Oqpsk, false)).unwrap();
    decoder
        .assembler_mut()
        .place_mcu(APID, 0, 0, &[[200_u8; MCU_SIDE]; MCU_SIDE]);
    state.lrpt.downlink = LrptDownlink::new(LrptMode::Oqpsk, false);
    state.lrpt.image = Some(image.clone());
    state.lrpt.decoder = Some(decoder);
    handle_command(
        &mut state,
        &dsp_tx,
        UiToDsp::SetLrptDownlink(LrptDownlink::new(LrptMode::Qpsk, false)),
    );
    assert!(
        image.snapshot_channel(APID).is_some(),
        "flushed tail lands first"
    );
    handle_command(
        &mut state,
        &dsp_tx,
        UiToDsp::BeginLrptPass {
            image: image.clone(),
            from_wefax: false,
        },
    );
    assert!(
        image.snapshot_channel(APID).is_none(),
        "then the canvas is wiped"
    );
}

/// A precoding change alone (same modulation) also drops the
/// decoder so the next init builds the right FEC chain (#730).
#[test]
fn lrpt_precoding_change_drops_the_decoder() {
    use sdr_dsp::lrpt::LrptMode;
    let (dsp_tx, _dsp_rx) = mpsc::channel::<DspToUi>();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    let image = sdr_radio::lrpt_image::LrptImage::new();
    state.lrpt.downlink = LrptDownlink::new(LrptMode::Oqpsk, false);
    state.lrpt.decoder = Some(LrptDecoder::new(image.clone(), state.lrpt.downlink).unwrap());
    state.lrpt.image = Some(image);
    handle_command(
        &mut state,
        &dsp_tx,
        UiToDsp::SetLrptDownlink(LrptDownlink::new(LrptMode::Oqpsk, true)),
    );
    assert!(state.lrpt.decoder.is_none(), "decoder dropped for re-init");
    assert_eq!(
        state.lrpt.downlink,
        LrptDownlink::new(LrptMode::Oqpsk, true)
    );
}

#[test]
fn lrpt_empty_restart_preserves_the_last_manual_pass_until_clear() {
    const APID: u16 = 64;
    const GREY: u8 = 77;
    const LINE_WIDTH: usize = 8;
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    let image = sdr_radio::lrpt_image::LrptImage::new();
    state.lrpt.image = Some(image.clone());
    image.push_line(APID, &[GREY; LINE_WIDTH]);
    stop_source(&mut state, &tx, Ended::StopCommand);
    let first = rx
        .try_iter()
        .find_map(|msg| match msg {
            DspToUi::SourceStopped(image) => image,
            _ => None,
        })
        .expect("manual stop");
    image.retain_manual(&first);
    drop(first);
    for with_decoder in [false, true] {
        state.running = true;
        state.lrpt.image = Some(image.clone());
        state.lrpt.decoder = with_decoder.then(|| {
            sdr_radio::lrpt_decoder::LrptDecoder::new(image.clone(), state.lrpt.downlink).unwrap()
        });
        stop_source(&mut state, &tx, Ended::StopCommand);
        assert!(
            rx.try_iter()
                .any(|message| matches!(message, DspToUi::SourceStopped(None)))
        );
        assert_eq!(
            image.for_display().snapshot_channel(APID).unwrap().pixels[0],
            GREY
        );
        assert!(image.take_for_export().is_none());
    }
    image.clear();
    assert!(image.for_display().snapshot_channel(APID).is_none());
}

#[test]
fn lrpt_empty_satellite_handoff_keeps_manual_pixels_out_of_the_recorder() {
    const APID: u16 = 64;
    const GREY: u8 = 77;
    const LINE_WIDTH: usize = 8;
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    let image = sdr_radio::lrpt_image::LrptImage::new();
    state.lrpt.image = Some(image.clone());
    image.push_line(APID, &[GREY; LINE_WIDTH]);
    image.retain_manual(&image.take_for_export().unwrap());

    for handoff in [None, Some(WefaxHandoff::Tuned)] {
        state.wefax.handoff = handoff;
        handle_command(
            &mut state,
            &tx,
            UiToDsp::BeginLrptPass {
                image: image.clone(),
                from_wefax: handoff.is_some(),
            },
        );
        assert_eq!(image.for_display().channel_apids(), [] as [u16; 0]);
        handle_command(&mut state, &tx, UiToDsp::FinalizeLrptPass);
        assert!(matches!(
            rx.try_recv(),
            Ok(DspToUi::LrptPassFinalized(None))
        ));
        assert_eq!(
            image.for_display().snapshot_channel(APID).unwrap().pixels[0],
            GREY
        );
    }
}

#[test]
fn lrpt_failed_scheduled_start_releases_manual_image() {
    const APID: u16 = 64;
    const GREY: u8 = 77;
    const LINE_WIDTH: usize = 8;
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    let image = sdr_radio::lrpt_image::LrptImage::new();
    image.push_line(APID, &[GREY; LINE_WIDTH]);
    image.retain_manual(&image.take_for_export().unwrap());
    for from_wefax in [true, false] {
        // A queued transfer can arrive after its WEFAX tune was lost.
        // Direct startup instead arms the image before opening the source.
        for command in [
            UiToDsp::SetLrptDownlink(LrptDownlink::METEOR_M2),
            UiToDsp::BeginLrptPass {
                image: image.clone(),
                from_wefax,
            },
            UiToDsp::SetLrptImage(image.clone()),
        ] {
            handle_command(&mut state, &tx, command);
        }
        assert_eq!(image.awaiting_scheduled_rows(), !from_wefax);
        if !from_wefax {
            state.source_type = SourceType::File;
            state.file.path.clear();
            handle_command(&mut state, &tx, UiToDsp::Start);
            assert!(
                rx.try_iter()
                    .any(|msg| matches!(msg, DspToUi::SourceStopped(None)))
            );
        }
        assert_eq!(
            image.for_display().snapshot_channel(APID).unwrap().pixels[0],
            GREY
        );
    }
}

#[test]
fn lrpt_delayed_source_stop_cannot_promote_scheduled_rows_to_manual_reception() {
    check_scheduled_stop(None);
    check_scheduled_stop(Some(WefaxHandoff::Tuned));
}

fn check_scheduled_stop(handoff: Option<WefaxHandoff>) {
    const APID: u16 = 64;
    const GREY: u8 = 77;
    const LINE_WIDTH: usize = 8;
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    let image = sdr_radio::lrpt_image::LrptImage::new();
    state.wefax.handoff = handoff;
    for command in [
        UiToDsp::SetLrptDownlink(LrptDownlink::METEOR_M2),
        UiToDsp::BeginLrptPass {
            image: image.clone(),
            from_wefax: handoff.is_some(),
        },
        UiToDsp::SetLrptImage(image.clone()),
    ] {
        handle_command(&mut state, &tx, command);
    }
    image.push_line(APID, &[GREY; LINE_WIDTH]);
    stop_source(&mut state, &tx, Ended::StopCommand);
    let stopped = rx
        .try_iter()
        .find_map(|msg| match msg {
            DspToUi::SourceStopped(image) => image,
            _ => None,
        })
        .expect("scheduled stop");
    assert!(state.wefax.handoff.is_none());
    image.retain_manual(&stopped);
    assert_eq!(image.for_display().channel_apids(), [] as [u16; 0]);
    assert_eq!(stopped.channel_apids(), [APID]);
    image.push_line(APID, &[GREY; LINE_WIDTH]);
    let manual = image.take_for_export().expect("manual stop");
    image.retain_manual(&manual);
    assert_eq!(image.for_display().channel_apids(), [APID]);
}

#[test]
fn reset_imaging_decoders_clears_lrpt_image_without_a_decoder() {
    const APID: u16 = 64;
    const LINE_WIDTH: usize = 8;
    let (dsp_tx, _dsp_rx) = mpsc::channel::<DspToUi>();
    let mut state = DspState::new(dsp_tx).unwrap();
    let image = sdr_radio::lrpt_image::LrptImage::new();
    image.push_line(APID, &[0x80; LINE_WIDTH]);
    assert!(
        !image.channel_apids().is_empty(),
        "test premise: a line landed"
    );
    state.lrpt.image = Some(image);
    state.lrpt.decoder = None;

    reset_imaging_decoders(&mut state);

    let image = state.lrpt.image.as_ref().unwrap();
    assert!(
        image.channel_apids().is_empty(),
        "stale pixels survived the between-pass reset"
    );
}

#[test]
fn lrpt_scanner_event_reports_the_locked_filter_only_for_the_current_mode() {
    use sdr_types::DemodMode;
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.radio.set_mode(DemodMode::Lrpt).unwrap();
    for (mode, expected) in [(DemodMode::Lrpt, 144_000.0), (DemodMode::Nfm, 12_500.0)] {
        let key = sdr_scanner::ChannelKey {
            name: "test".into(),
            frequency_hz: 137_900_000,
        };
        state.scan.channels = vec![sdr_scanner::ScannerChannel {
            key: key.clone(),
            demod_mode: mode,
            bandwidth: 12_500.0,
            ctcss: None,
            voice_squelch: None,
            priority: 0,
            dwell_ms: 500,
            hang_ms: 250,
        }];
        apply_scanner_commands(
            &mut state,
            &tx,
            vec![sdr_scanner::ScannerCommand::ActiveChannelChanged(Some(key))],
        );
        assert!(
            matches!(rx.try_recv(), Ok(DspToUi::ScannerActiveChannelChanged { bandwidth, demod_mode, .. })
            if demod_mode==mode && (bandwidth - expected).abs()<f64::EPSILON)
        );
    }
}
