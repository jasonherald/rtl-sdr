//! What the user reads when the receiver is unplugged (#1057): the lost
//! connection, and antenna power only if it may have been on.

use super::*;
use crate::messages::GainEdit;
use sdr_types::SourceError;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

const UNIT: u64 = 1;
const ON_AIRSPY: &str = "The connection to Airspy 0000000000000001 was lost. Antenna power stays on \
                         only if the receiver still has power.";
const OFF_AIRSPY: &str = "The connection to Airspy 0000000000000001 was lost.";

/// A receiver that answers every call until it is unplugged, and no call
/// after that.
#[derive(Default)]
struct Plugged {
    pulled: Arc<AtomicBool>,
    /// The bias-T requests stall while it is still connected.
    bias_stalls: Arc<AtomicBool>,
    rtl_serial: Option<&'static str>,
    /// An Airspy has to send requests to stop. An RTL-SDR only ends its
    /// reader.
    stop_sends: bool,
    /// The start succeeds and the unplug follows it.
    starts_then_goes: bool,
    /// It reports no rate, which the controller cannot set up.
    no_rate: bool,
    /// What the next request says, whatever is behind it.
    says: Arc<Mutex<Option<SourceError>>>,
}

impl Plugged {
    fn answer(&self) -> Result<(), SourceError> {
        if let Some(error) = self.says.lock().unwrap().take() {
            return Err(error);
        }
        if self.pulled.load(Ordering::Acquire) {
            return Err(SourceError::Disconnected {
                cause: "gone".into(),
            });
        }
        Ok(())
    }
}

impl Source for Plugged {
    fn name(&self) -> &'static str {
        "plugged"
    }
    fn rtl_serial(&self) -> Option<&str> {
        self.rtl_serial
    }
    fn start(&mut self) -> Result<(), SourceError> {
        self.answer()?;
        self.pulled.store(self.starts_then_goes, Ordering::Release);
        Ok(())
    }
    fn stop(&mut self) -> Result<(), SourceError> {
        if self.stop_sends {
            self.answer()?;
        }
        Ok(())
    }
    fn tune(&mut self, _hz: f64) -> Result<(), SourceError> {
        self.answer()
    }
    fn sample_rates(&self) -> &[f64] {
        &[2_500_000.0]
    }
    fn sample_rate(&self) -> f64 {
        if self.no_rate {
            return 0.0;
        }
        2_500_000.0
    }
    fn set_sample_rate(&mut self, _hz: f64) -> Result<(), SourceError> {
        self.answer()
    }
    fn set_converter_offset(&mut self, _hz: f64) -> Result<(), SourceError> {
        self.answer()
    }
    fn set_gain_profile(&mut self, _manual: bool, _tenths: i32) -> Result<(), SourceError> {
        self.answer()
    }
    fn set_gain_by_index(&mut self, _index: u32) -> Result<(), SourceError> {
        self.answer()
    }
    fn set_rtl_agc(&mut self, _enabled: bool) -> Result<(), SourceError> {
        self.answer()
    }
    fn set_ppm_correction(&mut self, _ppm: i32) -> Result<(), SourceError> {
        self.answer()
    }
    fn set_offset_tuning(&mut self, _enabled: bool) -> Result<(), SourceError> {
        self.answer()
    }
    fn set_bias_tee(&mut self, _enabled: bool) -> Result<(), SourceError> {
        if self.bias_stalls.swap(false, Ordering::AcqRel) {
            return Err(SourceError::AntennaPower {
                state: sdr_types::PowerState::Unknown,
                cause: "stalled".into(),
            });
        }
        self.answer()
    }
    fn read_samples(
        &mut self,
        _output: &mut [Complex],
        _max_wait: Duration,
    ) -> Result<ReadOutcome, SourceError> {
        self.answer().map(|()| ReadOutcome::Idle)
    }
}

/// A session whose receiver has just been unplugged.
struct Session {
    state: DspState,
    tx: mpsc::Sender<DspToUi>,
    rx: mpsc::Receiver<DspToUi>,
    /// [`Plugged::says`] and [`Plugged::pulled`] of the receiver in use.
    says: Arc<Mutex<Option<SourceError>>>,
    pulled: Arc<AtomicBool>,
}

impl Session {
    fn unplugged(kind: SourceType, rtl_serial: Option<&'static str>, power: Option<bool>) -> Self {
        let (tx, rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        state.source_type = kind;
        state.airspy.unit = AirspyUnit::Serial(airspy_serial(UNIT));
        let source = Plugged {
            rtl_serial,
            stop_sends: kind == SourceType::Airspy,
            ..Default::default()
        };
        let pulled = Arc::clone(&source.pulled);
        let bias_stalls = Arc::clone(&source.bias_stalls);
        let says = Arc::clone(&source.says);
        state.source = Some(Box::new(source));
        state.running = true;
        bias::opened(&mut state, &tx);
        // The switch as it stands: acknowledged, or unknown after a request
        // that was not.
        bias_stalls.store(power.is_none(), Ordering::Release);
        let enabled = power.unwrap_or(true);
        bias::toggle(&mut state, &tx, &status(&rx), enabled);
        assert_eq!(status(&rx).enabled, power);
        pulled.store(true, Ordering::Release);
        Self {
            state,
            tx,
            rx,
            says,
            pulled,
        }
    }

    fn airspy(power: Option<bool>) -> Self {
        Self::unplugged(SourceType::Airspy, None, power)
    }

    fn read(&mut self) {
        let fft = SharedFftBuffer::new(self.state.frontend.fft_size());
        process_iq_block(&mut self.state, &self.tx, &fft);
    }

    /// Everything the user has been told since the unplug, and whether it
    /// was the kind of message that stays until it is dismissed.
    fn told(&self) -> Vec<(bool, String)> {
        drain(&self.rx)
            .into_iter()
            .filter_map(|event| match event {
                DspToUi::ReceiverReleaseFailed(text) => Some((true, text)),
                DspToUi::ReceiverFailed(text)
                | DspToUi::Error(text)
                | DspToUi::ScannerTuneLost(Some(text)) => Some((false, text)),
                _ => None,
            })
            .collect()
    }

    fn assert_stopped_with(&mut self, stays: bool, text: &str) {
        assert_eq!(self.told(), [(stays, text.to_owned())]);
        assert!(!self.state.running && self.state.source.is_none());
        let kept = self.state.bias.take_shutdown_report().release_failures;
        assert_eq!(kept.contains(text), stays);
    }
}

/// The release cannot confirm OFF, and the message does not say so: it is
/// the lost connection, and when antenna power stays on.
#[test]
fn disconnected_receiver_release_is_not_reported_as_unknown_power() {
    for power in [Some(true), None] {
        let mut read = Session::airspy(power);
        read.read();
        read.assert_stopped_with(true, ON_AIRSPY);

        let mut stop = Session::airspy(power);
        handle_command(&mut stop.state, &stop.tx, UiToDsp::Stop);
        stop.assert_stopped_with(true, ON_AIRSPY);
    }
}

#[test]
fn disconnected_receiver_with_antenna_power_off_is_a_lost_connection_alone() {
    let mut read = Session::airspy(Some(false));
    read.read();
    read.assert_stopped_with(false, OFF_AIRSPY);

    let mut stop = Session::airspy(Some(false));
    handle_command(&mut stop.state, &stop.tx, UiToDsp::Stop);
    stop.assert_stopped_with(false, OFF_AIRSPY);
}

/// The dongle without a serial gets an OFF request at every stop. That one
/// fails too, and is not reported a second time.
#[test]
fn disconnected_rtl_sdr_reads_the_same_with_and_without_a_serial() {
    const CLAUSE: &str = " Antenna power stays on only if the receiver still has power.";
    for (serial, named) in [
        (Some("unit-A"), "The connection to RTL-SDR unit-A was lost."),
        (None, "The connection to the RTL-SDR was lost."),
    ] {
        for power in [Some(true), None, Some(false)] {
            let powered = power != Some(false);
            let text = format!("{named}{}", if powered { CLAUSE } else { "" });
            let mut session = Session::unplugged(SourceType::RtlSdr, serial, power);
            session.read();
            session.assert_stopped_with(powered, &text);
        }
    }
    // Stop finds the unplug first, through that OFF request.
    let mut session = Session::unplugged(SourceType::RtlSdr, None, Some(true));
    handle_command(&mut session.state, &session.tx, UiToDsp::Stop);
    let text = format!("The connection to the RTL-SDR was lost.{CLAUSE}");
    session.assert_stopped_with(true, &text);
}

/// A command can find the unplug before a read does. It ends the session
/// with the same one message.
#[test]
fn command_that_finds_the_receiver_unplugged_stops_with_one_message() {
    let commands: [fn() -> UiToDsp; 4] = [
        || UiToDsp::Tune {
            id: 1,
            freq_hz: 107_000_000.0,
        },
        || UiToDsp::SetConverterOffset(120_000_000.0),
        || UiToDsp::SetSampleRate {
            id: crate::messages::RateEditId(1),
            rate_hz: 10_000_000.0,
        },
        || UiToDsp::SetAirspyGain {
            id: crate::messages::GainEditId(1),
            edit: GainEdit::Step(3),
        },
    ];
    for command in commands {
        let name = format!("{:?}", command());
        let mut session = Session::airspy(Some(true));
        handle_command(&mut session.state, &session.tx, command());
        assert!(!session.state.running, "{name}");
        session.assert_stopped_with(true, ON_AIRSPY);
    }
}

/// A bias-T request that finds it leaves power unknown. The next read
/// stops the source and does not repeat the message.
#[test]
fn bias_request_that_finds_the_receiver_unplugged_reports_it_once() {
    let rtl_text = "The connection to RTL-SDR unit-A was lost. Antenna power stays on only if the \
                    receiver still has power.";
    for (kind, serial, text) in [
        (SourceType::Airspy, None, ON_AIRSPY),
        (SourceType::RtlSdr, Some("unit-A"), rtl_text),
    ] {
        for enabled in [true, false] {
            let mut session = Session::unplugged(kind, serial, Some(true));
            bias::selection_changed(&mut session.state, &session.tx);
            let receiver = status(&session.rx);
            bias::toggle(&mut session.state, &session.tx, &receiver, enabled);
            let events = drain(&session.rx);
            let shown = events.iter().find_map(|event| match event {
                DspToUi::BiasTeeStatus(status) => Some(status.enabled),
                _ => None,
            });
            assert_eq!(shown, Some(None));
            let told = |event: &DspToUi| matches!(event, DspToUi::ReceiverReleaseFailed(told) if told == text);
            assert_eq!(events.iter().filter(|event| told(event)).count(), 1);
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, DspToUi::Error(_)))
            );
            session.read();
            assert_eq!(session.told(), []);
            assert!(!session.state.running);
        }
    }
}

/// A receiver that is unplugged while it starts, or right after that.
fn starting(kind: SourceType, requested: bool, open: Open) -> Session {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.sink.offline = true;
    state.source_type = kind;
    state.airspy.unit = AirspyUnit::Serial(airspy_serial(UNIT));
    if requested {
        state.bias.preferences.airspy.insert(airspy_serial(UNIT));
    }
    state.source_factory = Some(open);
    Session {
        state,
        tx,
        rx,
        says: Arc::default(),
        pulled: Arc::default(),
    }
}

type Open = fn(SourceType) -> Box<dyn Source>;

fn unplugged_in_start(_: SourceType) -> Box<dyn Source> {
    Box::new(RecordingSource {
        start_error: Some(SourceError::Disconnected {
            cause: "gone".into(),
        }),
        ..Default::default()
    })
}

/// It starts, and is gone before the controller has set up the rate that
/// it reports, which is no rate at all.
fn unplugged_after_start(_: SourceType) -> Box<dyn Source> {
    Box::new(Plugged {
        stop_sends: true,
        starts_then_goes: true,
        no_rate: true,
        ..Default::default()
    })
}

/// The start can have left antenna power on: the board may have come with
/// it on, and nobody knows whether the first OFF request arrived.
#[test]
fn start_that_loses_the_receiver_shows_the_lasting_message_alone() {
    for requested in [true, false] {
        let mut start = starting(SourceType::Airspy, requested, unplugged_in_start);
        handle_command(&mut start.state, &start.tx, UiToDsp::Start);
        start.assert_stopped_with(true, ON_AIRSPY);
    }
    let mut rtl = starting(SourceType::RtlSdr, false, unplugged_in_start);
    handle_command(&mut rtl.state, &rtl.tx, UiToDsp::Start);
    let text = "The connection to the RTL-SDR was lost. Antenna power stays on only if the \
                receiver still has power.";
    rtl.assert_stopped_with(true, text);
    // The restart after a source switch opens the receiver the same way.
    let mut switch = starting(SourceType::File, false, unplugged_in_start);
    switch.state.running = true;
    let id = crate::messages::SourceSelectionId(1);
    let source_type = SourceType::Airspy;
    handle_command(
        &mut switch.state,
        &switch.tx,
        UiToDsp::SetSourceType { id, source_type },
    );
    assert_eq!(switch.told(), [(true, ON_AIRSPY.to_owned())]);
}

/// The session before was lost too. That report belongs to it, and the
/// new one is not silent.
#[test]
fn start_that_fails_on_a_second_unplug_reports_it_again() {
    for (requested, text) in [(true, ON_AIRSPY), (false, OFF_AIRSPY)] {
        let mut session = Session::airspy(Some(requested));
        session.read();
        session.assert_stopped_with(requested, text);
        // The shutdown report that the line above read took them away.
        if requested {
            let unit = airspy_serial(UNIT);
            session.state.bias.preferences.airspy.insert(unit);
        }
        session.state.source_factory = Some(unplugged_after_start);
        handle_command(&mut session.state, &session.tx, UiToDsp::Start);
        session.assert_stopped_with(requested, text);
    }
}

const RTL_CLAUSE: &str = "was lost. Antenna power stays on only if the receiver still has power.";

/// The dongle of the session before is not the one that this Start opens,
/// and a switch that was acknowledged then says nothing of this session:
/// the GPIO of a dongle stays as it was over a close.
#[test]
fn start_that_loses_an_unidentified_rtl_sdr_borrows_nothing_from_the_session_before() {
    let starts: [Open; 2] = [unplugged_in_start, unplugged_after_start];
    for open in starts {
        let mut session = Session::unplugged(SourceType::RtlSdr, Some("unit-A"), Some(false));
        session.read();
        session.assert_stopped_with(false, "The connection to RTL-SDR unit-A was lost.");
        session.state.source_factory = Some(open);
        handle_command(&mut session.state, &session.tx, UiToDsp::Start);
        let text = format!("The connection to the RTL-SDR {RTL_CLAUSE}");
        session.assert_stopped_with(true, &text);
    }
}

/// It is gone when the saved settings are put on it.
fn unplugged_in_replay(_: SourceType) -> Box<dyn Source> {
    Box::new(Plugged {
        rtl_serial: Some("unit-A"),
        starts_then_goes: true,
        ..Default::default()
    })
}

#[test]
fn start_whose_saved_rtl_sdr_settings_find_the_unplug_shows_one_message() {
    let mut start = starting(SourceType::RtlSdr, false, unplugged_in_replay);
    start.state.rtl.ppm_correction = 1;
    start.state.rtl.offset_tuning_enabled = true;
    start.state.rtl.tuner_gain_index = Some(0);
    handle_command(&mut start.state, &start.tx, UiToDsp::Start);
    start.read();
    start.assert_stopped_with(
        true,
        &format!("The connection to RTL-SDR unit-A {RTL_CLAUSE}"),
    );
}

/// The request fails in another way, and the stop that follows is the
/// first to find the receiver gone. The failed request has the same cause.
#[test]
fn unplug_found_by_the_stop_after_a_failed_change_leaves_one_message() {
    let tune = SourceError::TuneRestoreFailed {
        tune: "write".into(),
        restore: "write".into(),
    };
    let gain = SourceError::GainRestoreFailed {
        change: "write".into(),
        restore: "write".into(),
    };
    let edit = GainEdit::Step(3);
    let id = crate::messages::GainEditId(1);
    for (error, command) in [
        (
            tune,
            UiToDsp::Tune {
                id: 1,
                freq_hz: 107_000_000.0,
            },
        ),
        (gain, UiToDsp::SetAirspyGain { id, edit }),
    ] {
        let mut session = Session::airspy(Some(true));
        session.says.lock().unwrap().replace(error);
        handle_command(&mut session.state, &session.tx, command);
        session.assert_stopped_with(true, ON_AIRSPY);
    }
}

#[test]
fn rtl_agc_write_ends_playback_only_if_the_receiver_is_unplugged() {
    let mut lost = Session::unplugged(SourceType::RtlSdr, Some("unit-A"), Some(false));
    handle_command(&mut lost.state, &lost.tx, UiToDsp::SetRtlAgc(true));
    lost.assert_stopped_with(false, "The connection to RTL-SDR unit-A was lost.");

    let mut refused = Session::unplugged(SourceType::RtlSdr, Some("unit-A"), Some(false));
    refused.pulled.store(false, Ordering::Release);
    let error = SourceError::Gain {
        state: sdr_types::GainState::Unknown,
        cause: "RTL AGC: write".into(),
    };
    let text = "Gain change failed: RTL AGC: write. The receiver's gain is unknown".to_owned();
    refused.says.lock().unwrap().replace(error);
    handle_command(&mut refused.state, &refused.tx, UiToDsp::SetRtlAgc(true));
    assert_eq!(refused.told(), [(false, text)]);
    assert!(refused.state.running && refused.state.source.is_some());
}
