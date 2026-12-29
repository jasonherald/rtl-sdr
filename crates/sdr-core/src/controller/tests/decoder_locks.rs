//! ACARS and Orbcomm both force the frontend to decimation 1, and each
//! puts back "the decimation before me" when it lets go. Only one of them
//! may hold the receiver at a time (#1063): the second engage is refused.
use super::recording_acars::MiniLikeSource;
use super::*;
use crate::acars_airband_lock::AcarsEnableError;

/// The two sample rates an Airspy R2 offers.
const R2_RATES_HZ: [f64; 2] = [2_500_000.0, 10_000_000.0];
const R2_FULL_RATE_HZ: f64 = 10_000_000.0;
/// The decimation the user chose before switching either decoder on.
const USER_DECIMATION: u32 = 32;
/// Both locks run the frontend undecimated.
const LOCKED_DECIMATION: u32 = 1;
/// Middle of the Orbcomm downlink band: a full-rate span around it holds
/// every channel, so the bank can be built.
const ORBCOMM_BAND_CENTER_HZ: f64 = 137_500_000.0;

/// An R2-like receiver playing WFM at its full rate with the user's
/// decimation.
fn r2_playing() -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_factory = Some(|_| {
        Box::new(MiniLikeSource {
            rate: R2_FULL_RATE_HZ,
            rates: &R2_RATES_HZ,
        })
    });
    // Starts without an audio server, which a test machine may not have.
    state.audio_sink = AudioSinkSlot::network("127.0.0.1", 0, sdr_types::Protocol::TcpClient);
    for command in [
        UiToDsp::RestoreSampleRates {
            rtl_hz: DEFAULT_SAMPLE_RATE,
            airspy_hz: 10_000_000,
        },
        select_source(1, SourceType::Airspy),
        UiToDsp::SetDemodMode(sdr_types::DemodMode::Wfm),
        UiToDsp::Start,
        UiToDsp::SetDecimation(USER_DECIMATION),
    ] {
        handle_command(&mut state, &tx, command);
    }
    let events = drain(&rx);
    assert_eq!(geometry(&state), user_geometry(), "{events:?}");
    (state, tx, rx)
}

/// Source rate and frontend decimation, the two things a lock changes.
fn geometry(state: &DspState) -> (f64, u32) {
    (state.sample_rate, state.frontend.decim_ratio())
}

fn user_geometry() -> (f64, u32) {
    (R2_FULL_RATE_HZ, USER_DECIMATION)
}

/// Build Orbcomm's bank the way its first decoded block does.
fn build_orbcomm_bank(state: &mut DspState, tx: &mpsc::Sender<DspToUi>) {
    orbcomm_decode_tap(
        &mut state.orbcomm_bank,
        &mut state.orbcomm_init_failed,
        &mut state.orbcomm_geometry,
        state.sample_rate,
        ORBCOMM_BAND_CENTER_HZ,
        &[],
        &mut Vec::new(),
        tx,
    );
    assert!(state.orbcomm_bank.is_some(), "test setup: no Orbcomm bank");
}

fn send_all(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, commands: [UiToDsp; 4]) {
    for command in commands {
        handle_command(state, tx, command);
    }
}

#[test]
fn orbcomm_engage_refused_while_acars_engaged() {
    let (mut state, tx, rx) = r2_playing();
    handle_command(&mut state, &tx, UiToDsp::SetAcarsEnabled(true));
    let events = drain(&rx);
    assert!(state.acars_pre_lock.is_some(), "{events:?}");
    let locked = geometry(&state);

    handle_command(&mut state, &tx, UiToDsp::SetOrbcommEnabled(true));

    let events = drain(&rx);
    assert!(!state.orbcomm_enabled && state.orbcomm_pre_decim.is_none());
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DspToUi::OrbcommEnabledChanged(false))),
        "{events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DspToUi::Error(message) if message.contains("ACARS"))),
        "{events:?}"
    );
    assert_eq!(geometry(&state), locked, "ACARS keeps the receiver");
    assert!(state.acars_pre_lock.is_some() && state.acars_bank.is_some());
}

#[test]
fn acars_engage_refused_while_orbcomm_engaged() {
    let (mut state, tx, rx) = r2_playing();
    handle_command(&mut state, &tx, UiToDsp::SetOrbcommEnabled(true));
    build_orbcomm_bank(&mut state, &tx);
    let events = drain(&rx);
    assert!(state.orbcomm_enabled, "{events:?}");

    handle_command(&mut state, &tx, UiToDsp::SetAcarsEnabled(true));

    let acks: Vec<_> = drain(&rx)
        .into_iter()
        .filter_map(|event| match event {
            DspToUi::AcarsEnabledChanged(ack) => Some(ack),
            _ => None,
        })
        .collect();
    assert_eq!(acks, [Err(AcarsEnableError::OrbcommActive)]);
    assert!(
        AcarsEnableError::OrbcommActive
            .to_string()
            .contains("Orbcomm")
    );
    assert!(state.acars_pre_lock.is_none() && state.acars_bank.is_none());
    assert_eq!(
        geometry(&state),
        (R2_FULL_RATE_HZ, LOCKED_DECIMATION),
        "Orbcomm keeps the receiver"
    );
    assert_eq!(state.orbcomm_pre_decim, Some(USER_DECIMATION));
    assert!(state.orbcomm_enabled && state.orbcomm_bank.is_some());
}

#[test]
fn releasing_acars_after_a_refused_orbcomm_engage_restores_the_users_decimation() {
    let (mut state, tx, _rx) = r2_playing();

    send_all(
        &mut state,
        &tx,
        [
            UiToDsp::SetAcarsEnabled(true),
            UiToDsp::SetOrbcommEnabled(true),
            UiToDsp::SetAcarsEnabled(false),
            UiToDsp::SetOrbcommEnabled(false),
        ],
    );

    assert_eq!(geometry(&state), user_geometry());
    assert!(state.acars_pre_lock.is_none() && !state.orbcomm_enabled);
}

#[test]
fn releasing_orbcomm_after_a_refused_acars_engage_restores_the_users_decimation() {
    let (mut state, tx, _rx) = r2_playing();

    send_all(
        &mut state,
        &tx,
        [
            UiToDsp::SetOrbcommEnabled(true),
            UiToDsp::SetAcarsEnabled(true),
            UiToDsp::SetOrbcommEnabled(false),
            UiToDsp::SetAcarsEnabled(false),
        ],
    );

    assert_eq!(geometry(&state), user_geometry());
    assert!(state.acars_pre_lock.is_none() && !state.orbcomm_enabled);
}
