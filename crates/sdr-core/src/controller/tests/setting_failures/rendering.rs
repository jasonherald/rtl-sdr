//! Every [`SourceError`] as the user reads it, whichever request got it.
use super::super::cluster::refused::{channel, hops};
use super::*;
use sdr_types::OutOfTunerRange;
use wording::{
    converter, failed_start_and_cleanup, lost_tune, power_at_start, reconnect, refused_tune,
    restart, satellite_return, satellite_tune, wefax_tune,
};

/// What the requests put before an error. The text of a variant starts
/// with a prefix of its own, see [`prefixes`].
const LEAD_INS: [&str; 19] = [
    "Start failed",
    "Source switch failed",
    "Tune failed",
    "Satellite tune failed",
    "Could not restore 4235000 Hz after the satellite pass",
    "Sample rate failed",
    "Set gain failed",
    "AGC failed",
    "RTL AGC failed",
    "Airspy gain change failed",
    "Direct sampling failed",
    "Offset tuning failed",
    "PPM correction failed",
    "Converter offset failed",
    "Source error",
    "Retry failed",
    "Take control failed",
    "Cluster scan stopped · Could not tune",
    "Search failed · Could not tune",
];

/// Name every variant once. The match does not compile while one is
/// missing, and [`VARIANTS`] has to have a row for each name.
macro_rules! variants {
    ($($name:ident)+) => {
        const NAMES: &[&str] = &[$(stringify!($name)),+];

        fn name(error: &SourceError) -> &'static str {
            match error {
                $(SourceError::$name { .. } => stringify!($name),)+
            }
        }
    };
}

variants! {
    RxTerminated DeviceNotFound OpenFailed StartCleanupFailed TuneFailed AntennaPower
    OutOfTunerRange TuneRestoreFailed GainRestoreFailed Gain SampleRate InvalidParameter
    NotRunning AlreadyRunning ReadFailed Disconnected Io Protocol TemporarilyUnavailable
    ControllerBusy AuthRequired AuthFailed
}

const VARIANTS: &[Make] = &[
    || SourceError::RxTerminated("Airspy RX ended".into()),
    || SourceError::DeviceNotFound("index 0".into()),
    || SourceError::OpenFailed("endpoint stalled".into()),
    failed_start_and_cleanup,
    refused_tune,
    power_at_start,
    || {
        SourceError::OutOfTunerRange(OutOfTunerRange {
            receiver: "Airspy",
            display_hz: 8_000_000.0,
            converter_offset_hz: 0.0,
            range: 24_000_000..1_900_000_000,
        })
    },
    lost_tune,
    || SourceError::GainRestoreFailed {
        change: "linearity step 3: endpoint stalled".into(),
        restore: "linearity step 14: endpoint stalled".into(),
    },
    || SourceError::Gain {
        state: GainState::Restored,
        cause: "linearity step 3: endpoint stalled. Previous Airspy gain restored".into(),
    },
    refused_rate,
    || SourceError::InvalidParameter("empty rate table".into()),
    || SourceError::NotRunning,
    || SourceError::AlreadyRunning,
    || SourceError::ReadFailed("Airspy RX ended".into()),
    || SourceError::Disconnected {
        cause: "device lost".into(),
    },
    || SourceError::Io(std::io::Error::other("reset")),
    || SourceError::Protocol("not an rtl_tcp server".into()),
    || SourceError::TemporarilyUnavailable("busy".into()),
    || SourceError::ControllerBusy,
    || SourceError::AuthRequired,
    || SourceError::AuthFailed,
];

/// A receiver, the call to it that fails, and the request that makes it.
type Request = (SourceType, Call, fn(&mut Session));

/// Requests that put a text on the screen.
const REQUESTS: [Request; 25] = [
    (SourceType::Airspy, Call::Rate, |s| {
        s.command(rate(RATES_HZ[0]));
    }),
    (SourceType::RtlSdr, Call::Rate, |s| {
        s.command(rate(RATES_HZ[0]));
    }),
    (SourceType::Airspy, Call::Rate, |s| {
        s.command(UiToDsp::SetAcarsEnabled(true));
    }),
    (SourceType::Airspy, Call::Gain, |s| {
        s.command(airspy_gain(3));
    }),
    (SourceType::RtlSdr, Call::Gain, |s| {
        s.command(UiToDsp::SetGain(30.0));
    }),
    (SourceType::RtlSdr, Call::Gain, |s| {
        s.command(UiToDsp::SetAgc(true));
    }),
    (SourceType::RtlSdr, Call::Gain, |s| {
        s.command(UiToDsp::SetRtlAgc(true));
    }),
    (SourceType::RtlSdr, Call::Gain, restart_with_a_gain_index),
    (SourceType::RtlSdr, Call::Gain, |s| {
        s.command(UiToDsp::SetDirectSampling(0));
    }),
    (SourceType::RtlSdr, Call::Input, |s| {
        s.command(UiToDsp::SetDirectSampling(0));
    }),
    (SourceType::RtlSdr, Call::Input, |s| {
        s.command(UiToDsp::SetOffsetTuning(true));
    }),
    (SourceType::RtlSdr, Call::Input, |s| {
        s.command(UiToDsp::SetPpmCorrection(1));
    }),
    (SourceType::Airspy, Call::Tune, converter),
    (SourceType::Airspy, Call::Start, restart),
    (SourceType::RtlSdr, Call::Start, |s| {
        s.command(select_source(1, SourceType::Airspy));
    }),
    (SourceType::Airspy, Call::Tune, |s| {
        s.command(tune_request(107_000_000.0));
    }),
    (SourceType::Airspy, Call::Tune, |s| {
        s.command(UiToDsp::SetAcarsEnabled(true));
    }),
    (SourceType::Airspy, Call::Tune, satellite_tune),
    (SourceType::Airspy, Call::Tune, satellite_return),
    (SourceType::Airspy, Call::Tune, wefax_tune),
    (SourceType::Airspy, Call::Read, |s| {
        let fft = SharedFftBuffer::new(s.state.frontend.fft_size());
        process_iq_block(&mut s.state, &s.tx, &fft);
    }),
    (SourceType::Airspy, Call::Bias, |s| toggle_bias(s, true)),
    (SourceType::RtlSdr, Call::Bias, |s| toggle_bias(s, true)),
    (SourceType::RtlSdr, Call::Bias, |s| toggle_bias(s, false)),
    (SourceType::Airspy, Call::Stop, |s| s.command(UiToDsp::Stop)),
];

pub(super) fn toggle_bias(session: &mut Session, enabled: bool) {
    bias::selection_changed(&mut session.state, &session.tx);
    let events = drain(&session.rx).into_iter();
    let receiver = events.rev().find_map(|event| match event {
        DspToUi::BiasTeeStatus(status) => Some(status),
        _ => None,
    });
    let receiver = receiver.expect("a bias-T status");
    bias::toggle(&mut session.state, &session.tx, &receiver, enabled);
}

fn restart_with_a_gain_index(session: &mut Session) {
    session.command(UiToDsp::Stop);
    session.state.rtl.tuner_gain_index = Some(0);
    session.command(UiToDsp::Start);
}

/// `text` up to its cause, in lower case, if it has both.
fn before_the_cause(text: &str) -> Option<String> {
    let (prefix, _) = text.split_once([':', '('])?;
    Some(prefix.trim().to_lowercase())
}

/// Everything that can stand before a cause: the prefix of each variant,
/// from its own text, and the lead-ins. The text of a failed bias-T request
/// is the receiver's account alone, so it has no prefix.
fn prefixes() -> Vec<String> {
    let errors = VARIANTS.iter().map(|make| make());
    let prefixed = errors.filter(|error| !matches!(error, SourceError::AntennaPower { .. }));
    let own = prefixed.map(|error| error.to_string());
    let own = own.filter_map(|text| before_the_cause(&text));
    own.chain(LEAD_INS.map(str::to_lowercase)).collect()
}

/// More than one prefix, wherever in the text.
fn repeats_a_prefix(text: &str, prefixes: &[String]) -> bool {
    let clauses = text.split(". ").flat_map(|sentence| {
        let ends = sentence.match_indices([':', '(']).map(|(end, _)| end);
        let starts = ends.clone().map(|end| end + 1);
        let clauses = std::iter::once(0).chain(starts).zip(ends);
        clauses.map(|(start, end)| sentence[start..end].trim().to_lowercase())
    });
    clauses.filter(|clause| prefixes.contains(clause)).count() > 1
}

/// One sentence that says "failed" of two things.
fn fails_twice(text: &str) -> bool {
    let twice = |sentence: &str| sentence.to_lowercase().matches("failed").count() > 1;
    text.split(". ").any(twice)
}

/// Whether an adapter can answer `call` with `error`. A change of a live
/// receiver that was undone is that setting's failure, whichever step
/// failed, so a failed open is the answer to a start only.
fn answers(kind: SourceType, call: Call, error: &SourceError) -> bool {
    use SourceError as E;
    let calls: &[Call] = match error {
        // The RTL-SDR undoes no gain.
        E::GainRestoreFailed { .. } if kind != SourceType::Airspy => &[],
        E::Gain { .. } | E::GainRestoreFailed { .. } => &[Call::Gain],
        E::SampleRate { .. } => &[Call::Rate],
        E::TuneRestoreFailed { .. } => &[Call::Rate, Call::Tune],
        E::DeviceNotFound(_) | E::OpenFailed(_) | E::StartCleanupFailed { .. } => &[Call::Start],
        // The RTL-SDR starts without a bias-T request.
        E::AntennaPower { .. } if kind != SourceType::Airspy => &[Call::Bias],
        E::AntennaPower { .. } => &[Call::Start, Call::Bias, Call::Stop],
        E::TuneFailed(_) => &[Call::Start, Call::Tune, Call::Input],
        E::OutOfTunerRange(_) => &[Call::Start, Call::Tune],
        E::ReadFailed(_) => &[Call::Tune, Call::Read, Call::Stop],
        E::InvalidParameter(_) => &[Call::Start, Call::Tune, Call::Rate, Call::Gain, Call::Input],
        // A network source.
        E::Io(_) | E::Protocol(_) | E::TemporarilyUnavailable(_) => &[Call::Start, Call::Read],
        _ => return true,
    };
    calls.contains(&call)
}

/// A scanner that is refused a hop marks the channel. Only one that lost
/// its tune says so.
fn scanner_hop(kind: SourceType, make: Make) -> Vec<String> {
    let mut session = Session::playing(kind);
    session.command(UiToDsp::UpdateScannerChannels(vec![channel()]));
    NEXT.set(Some((Call::Tune, make)));
    session.command(UiToDsp::SetScannerEnabled(true));
    assert!(NEXT.get().is_none(), "the scanner did not tune");
    session.texts()
}

/// Every text of every request that fails with `make`.
fn messages(make: Make) -> Vec<String> {
    let mut messages = Vec::new();
    let possible = |(kind, call, _): &Request| answers(*kind, *call, &make());
    for (kind, call, request) in REQUESTS.into_iter().filter(possible) {
        let mut session = Session::playing(kind);
        NEXT.set(Some((call, make)));
        request(&mut session);
        assert!(NEXT.get().is_none(), "{call:?} was not asked");
        let texts = session.texts();
        // A lost connection at the replay of Start is left to the bias-T
        // request after it, and this receiver fails one request only.
        let told_later = matches!(make(), SourceError::Disconnected { .. });
        assert!(told_later || !texts.is_empty(), "{call:?}: {}", make());
        messages.extend(texts);
    }
    for kind in [SourceType::Airspy, SourceType::RtlSdr] {
        if answers(kind, Call::Tune, &make()) {
            messages.extend(hops(kind, make));
            messages.extend(scanner_hop(kind, make));
        }
    }
    // The controller builds the `rtl_tcp` client itself, so only a value
    // that the client refuses can fail here.
    if matches!(make(), SourceError::InvalidParameter(_)) {
        messages.extend([false, true].map(reconnect));
    }
    messages
}

#[test]
fn source_error_rendering_has_one_prefix() {
    let covered: Vec<_> = VARIANTS.iter().map(|make| name(&make())).collect();
    assert_eq!(covered, NAMES, "one row for each variant, in this order");

    let prefixes = prefixes();
    let mut wrong = Vec::new();
    for (make, name) in VARIANTS.iter().zip(NAMES) {
        let texts = messages(*make);
        let not_a_sentence = |text: &&String| {
            let mut sentences = text.split(". ");
            sentences.any(|sentence| sentence.starts_with(char::is_lowercase))
        };
        let repeated = |text: &&String| {
            text.contains("..") || repeats_a_prefix(text, &prefixes) || fails_twice(text)
        };
        let own = make().to_string();
        let broken = texts.iter().chain([&own]).filter(repeated);
        let broken = broken.chain(texts.iter().filter(not_a_sentence));
        wrong.extend(broken.map(|text| format!("{name}: {text}")));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
