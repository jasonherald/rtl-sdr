use super::*;
use crate::acars_airband_lock::AcarsRegion;

mod refused_lines;

/// Volume that differs from the default, so the assertion proves the
/// command arrived.
const ROUTED_VOLUME: f32 = 0.25;
/// File path that differs from the default.
const ROUTED_FILE: &str = "routed.wav";
/// PPM correction that differs from the default of zero.
const ROUTED_PPM: i32 = 7;

/// One command per routing group, each with an effect the state shows.
#[test]
fn one_command_from_each_group_reaches_its_handler() {
    let (tx, _events) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.lrpt.image = Some(sdr_radio::lrpt_image::LrptImage::new());
    let (reply, _report) = mpsc::channel();

    handle_command(&mut state, &tx, UiToDsp::Shutdown(reply));
    handle_command(&mut state, &tx, UiToDsp::SetFilePath(ROUTED_FILE.into()));
    handle_command(&mut state, &tx, UiToDsp::SetPpmCorrection(ROUTED_PPM));
    handle_command(&mut state, &tx, UiToDsp::SetSquelchEnabled(true));
    handle_command(&mut state, &tx, UiToDsp::SetVolume(ROUTED_VOLUME));
    handle_command(&mut state, &tx, UiToDsp::ClearLrptImage);
    handle_command(&mut state, &tx, UiToDsp::SetScannerEnabled(true));
    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetAcarsRegion(AcarsRegion::Europe),
    );

    assert!(state.shutdown_reply.is_some(), "source group");
    assert_eq!(
        state.file.path,
        std::path::Path::new(ROUTED_FILE),
        "device group"
    );
    assert_eq!(state.rtl.ppm_correction, ROUTED_PPM, "tuner group");
    assert!(state.radio.if_chain().squelch_active(), "signal group");
    assert!(
        (state.volume - ROUTED_VOLUME).abs() < f32::EPSILON,
        "output group"
    );
    assert!(state.lrpt.image.is_none(), "imaging group");
    assert!(state.scan.scanner.is_enabled(), "scan group");
    assert_eq!(state.acars.region, AcarsRegion::Europe, "decoder group");
}

/// Squelch level that differs from the default.
const ROUTED_SQUELCH_DB: f32 = -42.0;
/// Notch frequency that differs from the default.
const ROUTED_NOTCH_HZ: f32 = 1_750.0;
/// Display rate that differs from the default.
const ROUTED_FFT_RATE: f64 = 12.0;
/// Network source endpoint that differs from the default.
const ROUTED_HOST: &str = "192.0.2.7";
const ROUTED_PORT: u16 = 4321;
/// Audio output node the test selects.
const ROUTED_NODE: &str = "routed-node";

fn fresh_state() -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (tx, events) = mpsc::channel();
    (DspState::new(tx.clone()).unwrap(), tx, events)
}

#[test]
fn demodulator_settings_reach_the_radio() {
    let (mut state, tx, _events) = fresh_state();
    for cmd in [
        UiToDsp::SetSquelch(ROUTED_SQUELCH_DB),
        // The default mode does not allow the noise blanker.
        UiToDsp::SetDemodMode(sdr_types::DemodMode::Am),
        UiToDsp::SetNbEnabled(true),
        UiToDsp::SetNotchEnabled(true),
        UiToDsp::SetNotchFrequency(ROUTED_NOTCH_HZ),
        UiToDsp::SetDeemphasis(sdr_radio::DeemphasisMode::Eu50),
    ] {
        handle_command(&mut state, &tx, cmd);
    }
    let radio = &state.radio;
    assert!((radio.if_chain().squelch_level() - ROUTED_SQUELCH_DB).abs() < f32::EPSILON);
    assert!(radio.if_chain().nb_enabled());
    assert!(radio.af_chain().notch_enabled());
    assert!((radio.af_chain().notch_frequency() - ROUTED_NOTCH_HZ).abs() < f32::EPSILON);
    assert_eq!(radio.deemphasis_mode(), sdr_radio::DeemphasisMode::Eu50);
}

/// With no receiver open, each setting is kept for the next start.
#[test]
fn receiver_settings_are_kept_for_the_next_start() {
    let (mut state, tx, _events) = fresh_state();
    let network = UiToDsp::SetNetworkConfig {
        hostname: ROUTED_HOST.into(),
        port: ROUTED_PORT,
        protocol: sdr_types::Protocol::Udp,
    };
    for cmd in [
        network,
        UiToDsp::SetOffsetTuning(true),
        UiToDsp::SetRtlAgc(true),
        UiToDsp::SetIqInversion(true),
        UiToDsp::SetFftRate(ROUTED_FFT_RATE),
    ] {
        handle_command(&mut state, &tx, cmd);
    }
    assert_eq!(state.network.host, ROUTED_HOST);
    assert_eq!(state.network.port, ROUTED_PORT);
    assert_eq!(state.network.protocol, sdr_types::Protocol::Udp);
    assert!(
        state.rtl.offset_tuning_enabled && state.rtl.agc_enabled && state.conditioning.invert_iq
    );
    assert!((state.fft.rate - ROUTED_FFT_RATE).abs() < f64::EPSILON);
}

#[test]
fn sstv_image_handle_attaches_and_detaches() {
    let (mut state, tx, _events) = fresh_state();
    let image = sdr_radio::sstv_image::SstvImage::new();

    handle_command(&mut state, &tx, UiToDsp::SetSstvImage(image.handle()));
    assert!(state.sstv.image.is_some());

    handle_command(&mut state, &tx, UiToDsp::ClearSstvImage);
    assert!(state.sstv.image.is_none());
}

#[test]
fn audio_device_choice_is_remembered_without_an_error() {
    let (mut state, tx, events) = fresh_state();

    handle_command(&mut state, &tx, UiToDsp::SetAudioDevice(ROUTED_NODE.into()));

    assert_eq!(state.sink.device_uid, ROUTED_NODE);
    assert!(
        events
            .try_iter()
            .all(|event| !matches!(event, DspToUi::Error(_)))
    );
}
