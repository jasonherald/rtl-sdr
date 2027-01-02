//! What the user reads when a receiver does not take a gain or a sample
//! rate, whichever request finds that out, and what is in force after it
//! (#1057). A lost connection is in `cluster/unplugged.rs`.
use super::cluster::unplugged::shown;
use super::*;
use crate::messages::{
    AgcType, AirspyGain, AirspyUnit, GainEdit, GainEditId, GainOutcome, RateEditId,
};
use sdr_types::{GainState, SourceError};
use std::cell::Cell;

mod rendering;
mod stored_gain;
mod wording;

/// The rates of the receiver. ACARS locks an Airspy at the first.
const RATES_HZ: [f64; 2] = [10_000_000.0, 2_500_000.0];
const RTL_CAUSE: &str = "30.0 dB: USB error: Pipe error";
const RTL_TEXT: &str =
    "Gain change failed: 30.0 dB: USB error: Pipe error. The receiver's gain is unknown";
const RATE_CAUSE: &str = "10.0 Msps: endpoint stalled";
const RATE_TEXT: &str = "Sample rate change failed: 10.0 Msps: endpoint stalled";

/// A request to an open receiver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Call {
    Start,
    Tune,
    Rate,
    Gain,
    /// Direct sampling, offset tuning or PPM correction.
    Input,
    Read,
    Bias,
    Stop,
}

type Make = fn() -> SourceError;

thread_local! {
    /// The request that fails next, and with what. Every [`Refusing`] of a
    /// test reads it, also the one that the controller opens.
    static NEXT: Cell<Option<(Call, Make)>> = const { Cell::new(None) };
    /// Whether a closed receiver refuses that request too.
    static REFUSES_CLOSED: Cell<bool> = const { Cell::new(false) };
}

/// A receiver that takes everything but the one request in [`NEXT`].
struct Refusing {
    open: bool,
    rate_hz: f64,
}

impl Refusing {
    fn create(_: SourceType) -> Box<dyn Source> {
        let rate_hz = RATES_HZ[1];
        Box::new(Self {
            open: false,
            rate_hz,
        })
    }

    fn answer(call: Call) -> Result<(), SourceError> {
        match NEXT.get() {
            Some((next, make)) if next == call => {
                NEXT.set(None);
                Err(make())
            }
            _ => Ok(()),
        }
    }

    /// A closed source stores a setting, unless the value is refused.
    fn write(&self, call: Call) -> Result<(), SourceError> {
        if self.open || REFUSES_CLOSED.get() {
            return Self::answer(call);
        }
        Ok(())
    }
}

impl Source for Refusing {
    fn name(&self) -> &'static str {
        "refusing"
    }
    fn start(&mut self) -> Result<(), SourceError> {
        Self::answer(Call::Start)?;
        self.open = true;
        Ok(())
    }
    fn stop(&mut self) -> Result<(), SourceError> {
        self.open = false;
        Self::answer(Call::Stop)
    }
    fn tune(&mut self, _hz: f64) -> Result<(), SourceError> {
        self.write(Call::Tune)
    }
    fn sample_rates(&self) -> &[f64] {
        &RATES_HZ
    }
    fn sample_rate(&self) -> f64 {
        self.rate_hz
    }
    fn set_sample_rate(&mut self, hz: f64) -> Result<(), SourceError> {
        self.write(Call::Rate)?;
        self.rate_hz = hz;
        Ok(())
    }
    fn read_samples(
        &mut self,
        _output: &mut [Complex],
        _max_wait: Duration,
    ) -> Result<ReadOutcome, SourceError> {
        self.write(Call::Read).map(|()| ReadOutcome::Idle)
    }
    fn set_converter_offset(&mut self, _hz: f64) -> Result<(), SourceError> {
        self.write(Call::Tune)
    }
    fn set_gain(&mut self, _tenths: i32) -> Result<(), SourceError> {
        self.write(Call::Gain)
    }
    fn set_gain_mode(&mut self, _manual: bool) -> Result<(), SourceError> {
        self.write(Call::Gain)
    }
    fn set_gain_by_index(&mut self, _index: u32) -> Result<(), SourceError> {
        self.write(Call::Gain)
    }
    fn set_gain_profile(&mut self, _manual: bool, _tenths: i32) -> Result<(), SourceError> {
        self.write(Call::Gain)
    }
    fn set_rtl_agc(&mut self, _enabled: bool) -> Result<(), SourceError> {
        self.write(Call::Gain)
    }
    /// Leaving direct sampling writes the gain again.
    fn set_direct_sampling(&mut self, _mode: i32) -> Result<(), SourceError> {
        self.write(Call::Input)?;
        self.write(Call::Gain)
    }
    fn set_offset_tuning(&mut self, _enabled: bool) -> Result<(), SourceError> {
        self.write(Call::Input)
    }
    fn set_ppm_correction(&mut self, _ppm: i32) -> Result<(), SourceError> {
        self.write(Call::Input)
    }
    fn rtl_serial(&self) -> Option<&str> {
        Some("unit-A")
    }
    fn set_bias_tee(&mut self, _enabled: bool) -> Result<(), SourceError> {
        self.write(Call::Bias)
    }
}

struct Session {
    state: DspState,
    tx: mpsc::Sender<DspToUi>,
    rx: mpsc::Receiver<DspToUi>,
}

impl Session {
    fn stopped(kind: SourceType) -> Self {
        NEXT.set(None);
        let (tx, rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        state.sink.offline = true;
        state.source_type = kind;
        state.airspy.unit = AirspyUnit::Serial(std::num::NonZeroU64::MIN);
        state.source_factory = Some(Refusing::create);
        state.rates.configured = RATES_HZ[1];
        Self { state, tx, rx }
    }

    fn playing(kind: SourceType) -> Self {
        let mut session = Self::stopped(kind);
        session.command(UiToDsp::Start);
        assert!(session.state.running);
        drain(&session.rx);
        session
    }

    fn command(&mut self, command: UiToDsp) {
        handle_command(&mut self.state, &self.tx, command);
    }

    /// Everything on the screen since the last look.
    fn texts(&self) -> Vec<String> {
        let events = self.rx.try_iter();
        events.filter_map(shown).map(|(_, text)| text).collect()
    }
}

fn airspy_gain(step: u8) -> UiToDsp {
    UiToDsp::SetAirspyGain {
        id: GainEditId(1),
        edit: GainEdit::Step(step),
    }
}

fn rate(hz: f64) -> UiToDsp {
    rate_request(1, hz)
}

fn unknown_gain() -> SourceError {
    SourceError::Gain {
        state: GainState::Unknown,
        cause: RTL_CAUSE.into(),
    }
}

fn refused_rate() -> SourceError {
    SourceError::SampleRate {
        cause: RATE_CAUSE.into(),
    }
}

/// The reply puts the control back on the gain that is in force, and the
/// next edit is taken.
#[test]
fn restored_airspy_gain_is_shown_again_with_one_text() {
    let mut session = Session::playing(SourceType::Airspy);
    let before = session.state.gain.airspy;
    NEXT.set(Some((Call::Gain, || SourceError::Gain {
        state: GainState::Restored,
        cause: "linearity step 3: endpoint stalled. Previous Airspy gain restored".into(),
    })));
    session.command(airspy_gain(3));
    let events = drain(&session.rx);
    assert_eq!(
        gain_replies(&events),
        [(before, GainOutcome::Rejected)],
        "{events:?}"
    );
    let texts: Vec<_> = events.into_iter().filter_map(shown).collect();
    let text = "Gain change failed: linearity step 3: endpoint stalled. Previous Airspy gain \
                restored";
    assert_eq!(texts, [(false, text.to_owned())]);
    assert!(session.state.running && !session.state.gain.reopen_required);
    session.command(airspy_gain(3));
    assert_eq!(session.state.gain.airspy.step, 3);
}

/// Nothing is known of the gain, so playback stops and the control waits
/// for the next Play. A second edit is refused without a second text.
#[test]
fn unknown_airspy_gain_stops_playback_with_one_text() {
    let failures: [(Make, &str); 2] = [
        (
            unknown_gain,
            "Gain change failed: 30.0 dB: USB error: Pipe error",
        ),
        (
            || SourceError::GainRestoreFailed {
                change: "stalled".into(),
                restore: "stalled".into(),
            },
            "Gain update failed (stalled). Restoring the previous gain also failed (stalled)",
        ),
    ];
    for (make, text) in failures {
        let mut session = Session::playing(SourceType::Airspy);
        let before = session.state.gain.airspy;
        NEXT.set(Some((Call::Gain, make)));
        session.command(airspy_gain(3));
        session.command(airspy_gain(4));
        let events = drain(&session.rx);
        assert_eq!(
            gain_replies(&events),
            [(before, GainOutcome::ReopenRequired); 2]
        );
        let texts: Vec<_> = events.into_iter().filter_map(shown).collect();
        let text = format!(
            "{text}. Airspy gain is unknown. Playback stopped. Press Play to restore the \
             previous setting."
        );
        assert_eq!(texts, [(false, text)]);
        assert!(!session.state.running && session.state.source.is_none());
    }
}

fn gain_replies(events: &[DspToUi]) -> Vec<(AirspyGain, GainOutcome)> {
    let replies = events.iter().filter_map(|event| match event {
        DspToUi::AirspyGainResult { gain, outcome, .. } => Some((*gain, *outcome)),
        _ => None,
    });
    replies.collect()
}

/// The RTL-SDR undoes no write. It plays on, and the text says that the
/// gain on the panel need not be the one in force.
#[test]
fn rtl_sdr_gain_failure_says_once_that_the_gain_is_unknown() {
    let commands: [fn() -> UiToDsp; 4] = [
        || UiToDsp::SetGain(30.0),
        || UiToDsp::SetGainByIndex(0),
        || UiToDsp::SetAgc(true),
        || UiToDsp::SetRtlAgc(true),
    ];
    for command in commands {
        let mut session = Session::playing(SourceType::RtlSdr);
        NEXT.set(Some((Call::Gain, unknown_gain)));
        session.command(command());
        assert_eq!(session.texts(), [RTL_TEXT], "{:?}", command());
        assert!(session.state.running && session.state.source.is_some());
    }
}

/// The command was another one than the setting that failed with it, so the
/// text names both.
#[test]
fn command_that_fails_at_another_setting_names_both() {
    const RESTORE: &str = "The previous setting could not be restored (gone)";
    let rows: [(SourceType, Call, Make, UiToDsp, String); 2] = [
        (
            SourceType::RtlSdr,
            Call::Gain,
            unknown_gain,
            UiToDsp::SetDirectSampling(0),
            format!(
                "Direct sampling: gain change failed: {RTL_CAUSE}. The receiver's gain is unknown"
            ),
        ),
        (
            SourceType::Airspy,
            Call::Tune,
            || SourceError::TuneRestoreFailed {
                tune: "tune failed: stalled".into(),
                restore: "gone".into(),
            },
            UiToDsp::SetConverterOffset(120_000_000.0),
            format!("Converter offset: tune failed: stalled. {RESTORE}"),
        ),
    ];
    for (kind, call, make, command, text) in rows {
        let mut session = Session::playing(kind);
        NEXT.set(Some((call, make)));
        session.command(command);
        assert_eq!(session.texts(), [text]);
        assert_eq!(session.state.running, kind == SourceType::RtlSdr);
    }
}

/// The saved gain index is put on the receiver after it has started.
#[test]
fn start_whose_saved_gain_fails_plays_with_one_text() {
    let mut session = Session::stopped(SourceType::RtlSdr);
    session.state.rtl.tuner_gain_index = Some(0);
    NEXT.set(Some((Call::Gain, unknown_gain)));
    session.command(UiToDsp::Start);
    assert_eq!(session.texts(), [RTL_TEXT]);
    assert!(session.state.running);
}

#[test]
fn refused_rate_keeps_the_rate_in_force_with_one_text() {
    for kind in [SourceType::Airspy, SourceType::RtlSdr] {
        let mut session = Session::playing(kind);
        NEXT.set(Some((Call::Rate, refused_rate)));
        session.command(rate(RATES_HZ[0]));
        let events = drain(&session.rx);
        let replies: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                DspToUi::AirspyRateResult {
                    id,
                    current_hz,
                    accepted,
                    ..
                } => Some((*id, *current_hz, *accepted)),
                _ => None,
            })
            .collect();
        // The RTL-SDR row is not answered.
        let expected = (RateEditId(1), RATES_HZ[1], false);
        assert_eq!(
            replies.first(),
            (kind == SourceType::Airspy).then_some(&expected)
        );
        assert!(rates_reported(&events).is_empty(), "{kind:?}");
        let texts: Vec<_> = events.into_iter().filter_map(shown).collect();
        assert_eq!(texts, [(false, RATE_TEXT.to_owned())], "{kind:?}");
        assert!(session.state.running && session.state.source.is_some());
        assert_eq!(session.state.sample_rate, RATES_HZ[1]);
    }
}

/// The stream is gone with the failed restore, whatever setting it was for.
#[test]
fn rate_that_cannot_be_put_back_stops_playback_with_one_text() {
    let mut session = Session::playing(SourceType::Airspy);
    NEXT.set(Some((Call::Rate, || SourceError::TuneRestoreFailed {
        tune: refused_rate().to_string(),
        restore: "2.5 Msps: endpoint stalled".into(),
    })));
    session.command(rate(RATES_HZ[0]));
    let text = format!(
        "{RATE_TEXT}. The previous setting could not be restored (2.5 Msps: endpoint stalled)"
    );
    assert_eq!(session.texts(), [text]);
    assert!(!session.state.running && session.state.source.is_none());
}

/// Once per lock request. The receiver took its rate from before, so it
/// plays on, and a lock that could not be released stays.
#[test]
fn rate_refused_to_the_acars_lock_shows_one_text_and_plays_on() {
    let text = "ACARS: sample rate change failed: 10.0 Msps: endpoint stalled";
    for kind in [SourceType::Airspy, SourceType::RtlSdr] {
        // On, off, and the lock that was armed before Play.
        for (engaged, enable) in [(false, true), (true, false)] {
            let mut session = Session::playing(kind);
            if engaged {
                session.command(UiToDsp::SetAcarsEnabled(true));
            }
            let before = session.state.sample_rate;
            assert_eq!(session.texts(), Vec::<String>::new());
            NEXT.set(Some((Call::Rate, refused_rate)));
            session.command(UiToDsp::SetAcarsEnabled(enable));
            assert_eq!(session.texts(), [text], "{kind:?} {enable}");
            assert!(session.state.running && session.state.source.is_some());
            assert_eq!(session.state.acars.pre_lock.is_some(), engaged);
            assert_eq!(session.state.sample_rate, before);
        }
        let mut session = Session::stopped(kind);
        session.command(UiToDsp::SetAcarsEnabled(true));
        NEXT.set(Some((Call::Rate, refused_rate)));
        session.command(UiToDsp::Start);
        assert_eq!(session.texts(), [text], "{kind:?} at Play");
        assert!(session.state.running && session.state.acars.pre_lock.is_none());
        assert_eq!(session.state.sample_rate, RATES_HZ[1]);
    }
}

/// A closed receiver takes no write. Every choice is stored for Play.
#[test]
fn settings_of_a_stopped_receiver_show_no_text() {
    let mut session = Session::stopped(SourceType::Airspy);
    NEXT.set(Some((Call::Gain, unknown_gain)));
    session.command(airspy_gain(3));
    session.command(rate(RATES_HZ[0]));
    session.command(UiToDsp::SetAgc(true));
    assert_eq!(session.texts(), Vec::<String>::new());
    assert_eq!(session.state.gain.airspy.agc, AgcType::Hardware);
}
