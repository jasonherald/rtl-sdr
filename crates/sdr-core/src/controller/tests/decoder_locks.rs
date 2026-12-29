//! ACARS and Orbcomm both force the frontend to decimation 1, and each
//! puts back "the decimation before me" when it lets go. Only one of them
//! may hold the receiver at a time (#1063): the second engage is refused.
//!
//! Each lock also changes the effective rate (the source rate after the
//! frontend's decimation), and ACARS changes the span the spectrum covers.
//! The UI learns both only from the controller's reports, and drops every
//! spectrum frame whose span differs from the last one reported (#1060).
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

fn r2() -> MiniLikeSource {
    MiniLikeSource {
        rate: R2_FULL_RATE_HZ,
        rates: &R2_RATES_HZ,
    }
}

/// An R2 that cannot tune to the airband. Engaging ACARS changes its rate,
/// fails at the retune, and has to roll back.
struct AirbandDeaf(MiniLikeSource);

impl Source for AirbandDeaf {
    fn name(&self) -> &'static str {
        "airband-deaf"
    }
    fn sample_rates(&self) -> &[f64] {
        self.0.sample_rates()
    }
    fn start(&mut self) -> Result<(), sdr_types::SourceError> {
        self.0.start()
    }
    fn stop(&mut self) -> Result<(), sdr_types::SourceError> {
        self.0.stop()
    }
    fn read_samples(
        &mut self,
        buf: &mut [Complex],
        max_wait: std::time::Duration,
    ) -> Result<ReadOutcome, sdr_types::SourceError> {
        self.0.read_samples(buf, max_wait)
    }
    fn sample_rate(&self) -> f64 {
        self.0.sample_rate()
    }
    fn set_sample_rate(&mut self, rate: f64) -> Result<(), sdr_types::SourceError> {
        self.0.set_sample_rate(rate)
    }
    fn tune(&mut self, frequency_hz: f64) -> Result<(), sdr_types::SourceError> {
        if frequency_hz.to_bits() == ACARS_CENTER_HZ.to_bits() {
            return Err(sdr_types::SourceError::TuneFailed("no airband".into()));
        }
        self.0.tune(frequency_hz)
    }
}

/// An R2-like receiver playing WFM at its full rate with the user's
/// decimation.
fn r2_playing() -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    playing(|_| Box::new(r2()))
}

/// The receiver `factory` makes, selected in WFM with the R2's full rate
/// saved, but not started.
fn stopped(
    factory: fn(SourceType) -> Box<dyn Source>,
) -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_factory = Some(factory);
    // Starts without an audio server, which a test machine may not have.
    state.audio_sink = AudioSinkSlot::network("127.0.0.1", 0, sdr_types::Protocol::TcpClient);
    for command in [
        UiToDsp::RestoreSampleRates {
            rtl_hz: DEFAULT_SAMPLE_RATE,
            airspy_hz: 10_000_000,
        },
        select_source(1, SourceType::Airspy),
        UiToDsp::SetDemodMode(sdr_types::DemodMode::Wfm),
    ] {
        handle_command(&mut state, &tx, command);
    }
    (state, tx, rx)
}

/// The receiver `factory` makes, playing WFM at the R2's full rate with the
/// user's decimation.
fn playing(
    factory: fn(SourceType) -> Box<dyn Source>,
) -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (mut state, tx, rx) = stopped(factory);
    handle_command(&mut state, &tx, UiToDsp::Start);
    handle_command(&mut state, &tx, UiToDsp::SetDecimation(USER_DECIMATION));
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

/// What the UI should be told while neither lock is engaged: the effective
/// rate and the span the spectrum covers.
fn user_report() -> (f64, f64) {
    (
        R2_FULL_RATE_HZ / f64::from(USER_DECIMATION),
        R2_FULL_RATE_HZ,
    )
}

/// The last `(effective rate, spectrum span)` the UI was told before the
/// decoder's on/off reply, or `None` when either was left out. The reply is
/// what makes the UI follow the new tuning, so the reports have to be there
/// by then.
fn report_before_reply(events: &[DspToUi]) -> Option<(f64, f64)> {
    let reply = events.iter().position(|event| {
        matches!(
            event,
            DspToUi::AcarsEnabledChanged(_) | DspToUi::OrbcommEnabledChanged(_)
        )
    });
    assert!(reply.is_some(), "no on/off reply in {events:?}");
    last_report(&events[..reply.unwrap()])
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

#[test]
fn acars_engage_and_release_echo_rate_and_span() {
    let (mut state, tx, rx) = r2_playing();

    handle_command(&mut state, &tx, UiToDsp::SetAcarsEnabled(true));

    assert_eq!(
        report_before_reply(&drain(&rx)),
        Some((ACARS_SOURCE_RATE_HZ, ACARS_SOURCE_RATE_HZ))
    );

    handle_command(&mut state, &tx, UiToDsp::SetAcarsEnabled(false));

    assert_eq!(report_before_reply(&drain(&rx)), Some(user_report()));
}

#[test]
fn a_failed_acars_engage_reports_the_rate_and_span_it_rolled_back_to() {
    let (mut state, tx, rx) = playing(|_| Box::new(AirbandDeaf(r2())));

    handle_command(&mut state, &tx, UiToDsp::SetAcarsEnabled(true));

    let events = drain(&rx);
    assert!(
        events.iter().any(|event| matches!(
            event,
            DspToUi::AcarsEnabledChanged(Err(AcarsEnableError::SourceRetuneFailed(_)))
        )),
        "{events:?}"
    );
    assert_eq!(geometry(&state), user_geometry(), "rolled back");
    assert_eq!(report_before_reply(&events), Some(user_report()));
}

#[test]
fn orbcomm_engage_and_release_echo_the_effective_rate() {
    let (mut state, tx, rx) = r2_playing();

    handle_command(&mut state, &tx, UiToDsp::SetOrbcommEnabled(true));

    assert_eq!(
        report_before_reply(&drain(&rx)),
        Some((R2_FULL_RATE_HZ, R2_FULL_RATE_HZ))
    );

    handle_command(&mut state, &tx, UiToDsp::SetOrbcommEnabled(false));

    assert_eq!(report_before_reply(&drain(&rx)), Some(user_report()));
}

/// The lock can be engaged before Play. Start then opens the receiver and
/// puts the lock back on it, and a later release has to widen the spectrum
/// again.
#[test]
fn play_under_the_acars_lock_and_the_release_after_it_report_rate_and_span() {
    let (mut state, tx, rx) = stopped(|_| Box::new(r2()));
    let user_decimation = state.frontend.decim_ratio();
    handle_command(&mut state, &tx, UiToDsp::SetAcarsEnabled(true));
    let events = drain(&rx);
    assert!(state.acars_pre_lock.is_some(), "{events:?}");

    handle_command(&mut state, &tx, UiToDsp::Start);

    assert_eq!(
        last_report(&drain(&rx)),
        Some((ACARS_SOURCE_RATE_HZ, ACARS_SOURCE_RATE_HZ))
    );

    handle_command(&mut state, &tx, UiToDsp::SetAcarsEnabled(false));

    assert_eq!(
        report_before_reply(&drain(&rx)),
        Some((
            R2_FULL_RATE_HZ / f64::from(user_decimation),
            R2_FULL_RATE_HZ
        ))
    );
}

/// Restoring the decimation is not atomic: the ratio is committed before
/// the frontend and VFO are rebuilt for it. When a rebuild then fails,
/// Orbcomm still switches off, so the UI has to be told the rate the
/// frontend was left at.
#[test]
fn an_orbcomm_release_whose_rebuild_fails_still_reports_the_committed_rate() {
    let (mut state, tx, rx) = r2_playing();
    handle_command(&mut state, &tx, UiToDsp::SetOrbcommEnabled(true));
    let _ = drain(&rx);
    // Only the VFO rebuild reads the bandwidth, and it cannot build a
    // channel filter with no width, so the ratio commits first.
    state.bandwidth = 0.0;

    handle_command(&mut state, &tx, UiToDsp::SetOrbcommEnabled(false));

    let events = drain(&rx);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DspToUi::Error(message) if message.contains("could not restore"))),
        "{events:?}"
    );
    assert_eq!(geometry(&state), user_geometry(), "the ratio was committed");
    assert_eq!(report_before_reply(&events), Some(user_report()));
}
