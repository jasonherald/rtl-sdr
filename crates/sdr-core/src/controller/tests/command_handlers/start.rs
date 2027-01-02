//! Play: what Start reports, and how it recovers when the ACARS airband
//! lock cannot be put back on the receiver it has just opened.
use super::*;
use crate::acars_airband_lock::{ACARS_FRONTEND_DECIM, AcarsEnableError, PreLockSnapshot};

const SINK_HOST: &str = "127.0.0.1";
/// Port 0 asks the OS for a free port, so a sink bound to it always starts.
const ANY_FREE_PORT: u16 = 0;
const FAKE_RECEIVER_NAME: &str = "started";
/// Gain table of the fake receiver, in tenths of a dB as drivers report it.
const GAIN_TABLE_TENTHS_DB: [i32; 4] = [0, 5, 125, 495];
const GAIN_TABLE_DB: [f64; 4] = [0.0, 0.5, 12.5, 49.5];

/// A receiver that takes any sample rate until it is started, and from
/// then on refuses the rates `refuses` picks out.
struct StartedSource {
    started: bool,
    rate: f64,
    refuses: fn(f64) -> bool,
}

impl StartedSource {
    fn boxed(refuses: fn(f64) -> bool) -> Box<dyn Source> {
        Box::new(Self {
            started: false,
            rate: 0.0,
            refuses,
        })
    }
}

impl Source for StartedSource {
    fn name(&self) -> &'static str {
        FAKE_RECEIVER_NAME
    }
    fn start(&mut self) -> Result<(), sdr_types::SourceError> {
        self.started = true;
        Ok(())
    }
    fn stop(&mut self) -> Result<(), sdr_types::SourceError> {
        Ok(())
    }
    fn tune(&mut self, _frequency_hz: f64) -> Result<(), sdr_types::SourceError> {
        Ok(())
    }
    fn sample_rates(&self) -> &[f64] {
        &[]
    }
    fn sample_rate(&self) -> f64 {
        self.rate
    }
    fn set_sample_rate(&mut self, rate: f64) -> Result<(), sdr_types::SourceError> {
        if self.started && (self.refuses)(rate) {
            return Err(sdr_types::SourceError::InvalidParameter("refused".into()));
        }
        self.rate = rate;
        Ok(())
    }
    fn read_samples(
        &mut self,
        _output: &mut [Complex],
        _max_wait: Duration,
    ) -> Result<ReadOutcome, sdr_types::SourceError> {
        Ok(ReadOutcome::Idle)
    }
    fn gains(&self) -> &[i32] {
        &GAIN_TABLE_TENTHS_DB
    }
    fn set_gain_profile(
        &mut self,
        _manual: bool,
        _gain_tenths: i32,
    ) -> Result<(), sdr_types::SourceError> {
        Ok(())
    }
}

fn no_rate(_rate_hz: f64) -> bool {
    false
}

fn every_rate(_rate_hz: f64) -> bool {
    true
}

fn the_acars_rate(rate_hz: f64) -> bool {
    (rate_hz - ACARS_SOURCE_RATE_HZ).abs() < f64::EPSILON
}

/// A stopped controller whose next Start opens the receiver `factory` makes.
fn stopped(
    factory: fn(SourceType) -> Box<dyn Source>,
) -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_factory = Some(factory);
    // Starts without an audio server, which a test machine may not have.
    state.sink.slot =
        AudioSinkSlot::network(SINK_HOST, ANY_FREE_PORT, sdr_types::Protocol::TcpClient);
    (state, tx, rx)
}

/// Point the controller's network sink at `port` and make it the sink in use.
fn select_network_sink(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, port: u16) {
    SINK_HOST.clone_into(&mut state.sink.network_host);
    state.sink.network_port = port;
    state.sink.network_protocol = sdr_types::Protocol::TcpClient;
    handle_command(state, tx, UiToDsp::SetAudioSinkType(AudioSinkType::Network));
}

/// A port another listener already holds, so a sink cannot bind it. The
/// listener has to stay alive for as long as the port must stay taken.
fn taken_port() -> (std::net::TcpListener, u16) {
    let holder = std::net::TcpListener::bind((SINK_HOST, ANY_FREE_PORT)).unwrap();
    let port = holder.local_addr().unwrap().port();
    (holder, port)
}

/// Engage the airband lock before Play, as a restored session does at
/// launch, and return the tuning it has to give back.
fn lock_while_stopped(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    rx: &mpsc::Receiver<DspToUi>,
) -> PreLockSnapshot {
    handle_command(state, tx, UiToDsp::SetAcarsEnabled(true));
    let events = drain(rx);
    assert!(state.acars.pre_lock.is_some(), "not engaged: {events:?}");
    state.acars.pre_lock.clone().unwrap()
}

fn position(events: &[DspToUi], wanted: impl Fn(&DspToUi) -> bool) -> usize {
    let found = events.iter().position(wanted);
    assert!(found.is_some(), "event missing from {events:?}");
    found.unwrap()
}

fn is_device_info(event: &DspToUi) -> bool {
    matches!(event, DspToUi::DeviceInfo(_))
}

/// Either message of the reply Start sends once the receiver is playing.
fn is_start_reply(event: &DspToUi) -> bool {
    matches!(event, DspToUi::DisplayBandwidth(_) | DspToUi::DeviceInfo(_))
}

fn acars_acks(events: &[DspToUi]) -> Vec<Result<bool, AcarsEnableError>> {
    events
        .iter()
        .filter_map(|event| match event {
            DspToUi::AcarsEnabledChanged(ack) => Some(ack.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn start_while_playing_changes_nothing() {
    let (mut state, tx, rx) = stopped(|_| StartedSource::boxed(no_rate));
    state.running = true;

    handle_command(&mut state, &tx, UiToDsp::Start);

    let events = drain(&rx);
    assert!(state.source.is_none());
    assert!(events.is_empty(), "{events:?}");
}

#[test]
fn start_reports_the_receiver_and_its_gain_table_in_decibels() {
    let (mut state, tx, rx) = stopped(|_| StartedSource::boxed(no_rate));

    handle_command(&mut state, &tx, UiToDsp::Start);

    let events = drain(&rx);
    let gains = events.iter().find_map(|event| match event {
        DspToUi::GainList { gains, .. } => Some(gains.as_slice()),
        _ => None,
    });
    assert!(state.running);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DspToUi::DeviceInfo(name) if name == FAKE_RECEIVER_NAME)),
        "{events:?}"
    );
    assert_eq!(gains, Some(&GAIN_TABLE_DB[..]));
}

#[test]
fn a_started_network_sink_is_announced_before_the_receiver() {
    let (mut state, tx, rx) = stopped(|_| StartedSource::boxed(no_rate));
    select_network_sink(&mut state, &tx, ANY_FREE_PORT);
    drain(&rx);

    handle_command(&mut state, &tx, UiToDsp::Start);

    let events = drain(&rx);
    let streaming_to = format!("{SINK_HOST}:{ANY_FREE_PORT}");
    let active = position(&events, |event| {
        matches!(
            event,
            DspToUi::NetworkSinkStatus(NetworkSinkStatus::Active { endpoint, .. })
                if *endpoint == streaming_to
        )
    });
    assert!(active < position(&events, is_device_info), "{events:?}");
    assert!(!state.sink.offline);
}

/// The spectrum does not need audio: a sink that cannot start is reported
/// and the receiver plays anyway.
#[test]
fn a_network_sink_that_cannot_start_is_reported_and_the_receiver_still_plays() {
    let (holder, port) = taken_port();
    let (mut state, tx, rx) = stopped(|_| StartedSource::boxed(no_rate));
    select_network_sink(&mut state, &tx, port);
    drain(&rx);

    handle_command(&mut state, &tx, UiToDsp::Start);

    let events = drain(&rx);
    let failed = position(&events, |event| {
        matches!(
            event,
            DspToUi::NetworkSinkStatus(NetworkSinkStatus::Error { .. })
        )
    });
    assert!(failed < position(&events, is_device_info), "{events:?}");
    assert!(state.running && state.sink.offline);
    drop(holder);
}

/// Only a network sink reports through the network status row. Any other
/// sink's failure goes out as a general error.
#[test]
fn a_local_sink_that_cannot_start_is_reported_as_an_audio_error() {
    let (holder, port) = taken_port();
    let (mut state, tx, rx) = stopped(|_| StartedSource::boxed(no_rate));
    // Stands in for a missing audio server: the sink type stays Local
    // while the sink behind it cannot start.
    state.sink.slot = AudioSinkSlot::network(SINK_HOST, port, sdr_types::Protocol::TcpClient);

    handle_command(&mut state, &tx, UiToDsp::Start);

    let events = drain(&rx);
    let failed = position(
        &events,
        |event| matches!(event, DspToUi::Error(m) if m.starts_with("Audio output failed:")),
    );
    assert!(failed < position(&events, is_device_info), "{events:?}");
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, DspToUi::NetworkSinkStatus(_))),
        "{events:?}"
    );
    assert!(state.running && state.sink.offline);
    drop(holder);
}

/// Opening the receiver picks a decimation to suit the demodulator. The
/// lock reads the whole span, so Start has to take that decimation back.
#[test]
fn start_puts_the_acars_lock_back_on_the_opened_receiver() {
    let (mut state, tx, rx) = stopped(|_| StartedSource::boxed(no_rate));
    lock_while_stopped(&mut state, &tx, &rx);

    handle_command(&mut state, &tx, UiToDsp::Start);

    let events = drain(&rx);
    assert!(state.running && state.acars.pre_lock.is_some());
    assert_eq!(state.frontend.decim_ratio(), ACARS_FRONTEND_DECIM);
    assert!(the_acars_rate(state.sample_rate), "{}", state.sample_rate);
    assert!(
        state.acars.bank.is_none(),
        "the tap builds it at the live rate"
    );
    assert_eq!(acars_acks(&events), [], "{events:?}");
    // The lock reports its rate, and the start reports again. The status
    // bar and the spectrum keep the last of each (#1064).
    assert_eq!(
        last_report(&events),
        Some((state.sample_rate, state.sample_rate)),
        "{events:?}"
    );
}

/// The receiver refuses the lock's rate once it is running. Start gives
/// the user back the tuning they had, lock off, and reports both. The
/// decimation is the one that Play chooses for that rate, as without a
/// lock, and not the one set by hand while stopped (#1219).
#[test]
fn a_refused_acars_reassert_returns_the_receiver_to_the_users_tuning() {
    const BY_HAND: u32 = 4;
    let (mut state, tx, rx) = stopped(|_| StartedSource::boxed(the_acars_rate));
    handle_command(&mut state, &tx, UiToDsp::SetDecimation(BY_HAND));
    let before_lock = lock_while_stopped(&mut state, &tx, &rx);
    let if_rate_hz = state.radio.demod_config().if_sample_rate;
    let plays_ratio = auto_decimation_ratio(before_lock.source_rate_hz, if_rate_hz);
    assert_ne!(plays_ratio, BY_HAND);

    handle_command(&mut state, &tx, UiToDsp::Start);

    let events = drain(&rx);
    let acks = acars_acks(&events);
    assert!(
        matches!(
            &acks[..],
            [Err(AcarsEnableError::SourceRetuneFailed(_)), Ok(false)]
        ),
        "{acks:?}"
    );
    assert!(state.running && state.acars.pre_lock.is_none());
    assert_eq!(
        (state.sample_rate.to_bits(), state.center_freq.to_bits()),
        (
            before_lock.source_rate_hz.to_bits(),
            before_lock.center_freq_hz.to_bits()
        )
    );
    assert_eq!(state.frontend.decim_ratio(), plays_ratio);
    let released = position(&events, |event| {
        matches!(event, DspToUi::AcarsEnabledChanged(Ok(false)))
    });
    assert!(released < position(&events, is_device_info), "{events:?}");
}

/// The receiver refuses the lock's rate and the user's own. Nothing
/// coherent is left to play, so Start stops the receiver, keeps the
/// user's tuning for the next Play, and sends no start reply.
#[test]
fn an_acars_reassert_that_cannot_be_undone_stops_the_receiver() {
    let (mut state, tx, rx) = stopped(|_| StartedSource::boxed(every_rate));
    let before_lock = lock_while_stopped(&mut state, &tx, &rx);

    let start = || handle_command(&mut state, &tx, UiToDsp::Start);
    let ((), lines) = sdr_types::log_capture::capture("info", start);
    let closed: Vec<_> = lines
        .iter()
        .filter(|line| line.message == "source closed")
        .map(|line| line.field("reason"))
        .collect();
    assert_eq!(closed, [Some("acars_failed")]);

    let events = drain(&rx);
    let acks = acars_acks(&events);
    assert!(
        matches!(
            &acks[..],
            [Err(AcarsEnableError::SourceRetuneFailed(_)), Ok(false)]
        ),
        "{acks:?}"
    );
    assert!(!state.running && state.source.is_none() && state.acars.pre_lock.is_none());
    assert_eq!(
        (
            state.rates.configured.to_bits(),
            state.center_freq.to_bits()
        ),
        (
            before_lock.source_rate_hz.to_bits(),
            before_lock.center_freq_hz.to_bits()
        )
    );
    let stopped = position(&events, |event| matches!(event, DspToUi::SourceStopped(_)));
    assert!(!events[stopped..].iter().any(is_start_reply), "{events:?}");
}
