//! Every [`SourceError`] as the user reads it, whichever request got it.
use super::*;
use sdr_types::{OutOfTunerRange, PowerState};

/// One error of a variant, and the starts of all its messages that repeat a
/// prefix and are left as they are, with the reason on the row.
struct Row {
    make: Make,
    exceptions: &'static [&'static str],
}

const fn row(make: Make) -> Row {
    let exceptions = &[];
    Row { make, exceptions }
}

const fn known(make: Make, exceptions: &'static [&'static str]) -> Row {
    Row { make, exceptions }
}

/// What the requests put before an error. The text of a variant starts
/// with a prefix of its own, see [`prefixes`].
const LEAD_INS: [&str; 11] = [
    "Start failed",
    "Tune failed",
    "Satellite tune failed",
    "Sample rate failed",
    "Set gain failed",
    "AGC failed",
    "RTL AGC failed",
    "Airspy gain change failed",
    "Direct sampling failed",
    "Converter offset failed",
    "source rejected airband-lock retune",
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

const VARIANTS: &[Row] = &[
    row(|| SourceError::RxTerminated("Airspy RX ended".into())),
    // A start has no variant of its own yet. That is a later part of #1057.
    known(
        || SourceError::DeviceNotFound("index 0".into()),
        &["Start failed: device not found: "],
    ),
    known(
        || SourceError::OpenFailed("endpoint stalled".into()),
        &["Start failed: device open failed: "],
    ),
    known(
        || SourceError::StartCleanupFailed {
            start: SourceError::OpenFailed("endpoint stalled".into()).to_string(),
            cleanup: "receiver OFF unconfirmed".into(),
        },
        // Its `start` is the text of a failed open.
        &["Start failed: device open failed: "],
    ),
    known(
        || SourceError::TuneFailed("107.000 MHz: endpoint stalled".into()),
        // A refused tune, which is neither a gain nor a rate.
        &[
            "Tune failed: tune failed: ",
            "Converter offset failed: tune failed: ",
            "Satellite tune failed: tune failed: ",
            "Start failed: tune failed: ",
        ],
    ),
    known(
        || SourceError::AntennaPower {
            state: PowerState::Unknown,
            cause: "RTL-SDR bias-T request failed (endpoint stalled)".into(),
        },
        &["Start failed: RTL-SDR bias-T request failed ("],
    ),
    row(|| {
        SourceError::OutOfTunerRange(OutOfTunerRange {
            receiver: "Airspy",
            display_hz: 8_000_000.0,
            converter_offset_hz: 0.0,
            range: 24_000_000..1_900_000_000,
        })
    }),
    known(
        || SourceError::TuneRestoreFailed {
            tune: "tune failed: 107.000 MHz: endpoint stalled".into(),
            restore: "100.000 MHz: endpoint stalled".into(),
        },
        // The satellite reply and the ACARS lock put their own words first.
        &[
            "Satellite tune failed: tune failed: ",
            "ACARS: source rejected airband-lock retune: tune failed: ",
        ],
    ),
    row(|| SourceError::GainRestoreFailed {
        change: "linearity step 3: endpoint stalled".into(),
        restore: "linearity step 14: endpoint stalled".into(),
    }),
    row(|| SourceError::Gain {
        state: GainState::Restored,
        cause: "linearity step 3: endpoint stalled. Previous Airspy gain restored".into(),
    }),
    known(
        refused_rate,
        // The ACARS lock puts its own words first.
        &["ACARS: source rejected airband-lock retune: sample rate change failed: "],
    ),
    known(
        || SourceError::InvalidParameter("empty rate table".into()),
        // The value was wrong, and the receiver was not at fault.
        &[
            "Sample rate failed: invalid parameter: ",
            "ACARS: source rejected airband-lock retune: invalid parameter: ",
            "Airspy gain change failed: invalid parameter: ",
            "Set gain failed: invalid parameter: ",
            "AGC failed: invalid parameter: ",
            "RTL AGC failed: invalid parameter: ",
            "Direct sampling failed: invalid parameter: ",
            "Converter offset failed: invalid parameter: ",
            "Start failed: invalid parameter: ",
            "Tune failed: invalid parameter: ",
            "Satellite tune failed: invalid parameter: ",
        ],
    ),
    row(|| SourceError::NotRunning),
    row(|| SourceError::AlreadyRunning),
    known(
        || SourceError::ReadFailed("Airspy RX ended".into()),
        // A failed release or a stream that did not come back with a tune.
        &[
            "Tune failed: read failed: ",
            "Converter offset failed: read failed: ",
            "Satellite tune failed: read failed: ",
        ],
    ),
    row(|| SourceError::Disconnected {
        cause: "device lost".into(),
    }),
    known(
        || SourceError::Io(std::io::Error::other("reset")),
        &["Start failed: IO error: "],
    ),
    known(
        || SourceError::Protocol("not an rtl_tcp server".into()),
        &["Start failed: protocol error: "],
    ),
    known(
        || SourceError::TemporarilyUnavailable("busy".into()),
        &["Start failed: temporarily unavailable: "],
    ),
    row(|| SourceError::ControllerBusy),
    row(|| SourceError::AuthRequired),
    row(|| SourceError::AuthFailed),
];

/// A receiver, the call to it that fails, and the request that makes it.
type Request = (SourceType, Call, fn(&mut Session));

/// Requests that put a text on the screen.
const REQUESTS: [Request; 16] = [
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
    (SourceType::Airspy, Call::Tune, |s| {
        s.command(UiToDsp::SetConverterOffset(120_000_000.0));
    }),
    (SourceType::Airspy, Call::Start, |s| {
        s.command(UiToDsp::Stop);
        s.command(UiToDsp::Start);
    }),
    (SourceType::RtlSdr, Call::Start, |s| {
        s.command(select_source(1, SourceType::Airspy));
    }),
    (SourceType::Airspy, Call::Tune, |s| {
        s.command(tune_request(107_000_000.0));
    }),
    (SourceType::Airspy, Call::Tune, |s| {
        s.command(UiToDsp::TrySatelliteTune(137_900_000.0));
    }),
    (SourceType::Airspy, Call::Read, |s| {
        let fft = SharedFftBuffer::new(s.state.frontend.fft_size());
        process_iq_block(&mut s.state, &s.tx, &fft);
    }),
    (SourceType::RtlSdr, Call::Bias, |s| {
        bias::selection_changed(&mut s.state, &s.tx);
        let receiver = drain(&s.rx).into_iter().find_map(|event| match event {
            DspToUi::BiasTeeStatus(status) => Some(status),
            _ => None,
        });
        let receiver = receiver.expect("a bias-T status");
        bias::toggle(&mut s.state, &s.tx, &receiver, true);
    }),
];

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
/// from its own text, and the lead-ins.
fn prefixes() -> Vec<String> {
    let own = VARIANTS.iter().map(|row| (row.make)().to_string());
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
        E::AntennaPower { .. } => &[Call::Start, Call::Bias],
        E::TuneFailed(_) | E::OutOfTunerRange(_) => &[Call::Start, Call::Tune],
        E::ReadFailed(_) => &[Call::Tune, Call::Read],
        E::InvalidParameter(_) => &[Call::Start, Call::Tune, Call::Rate, Call::Gain],
        // A network source.
        E::Io(_) | E::Protocol(_) | E::TemporarilyUnavailable(_) => &[Call::Start, Call::Read],
        _ => return true,
    };
    calls.contains(&call)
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
    messages
}

#[test]
fn source_error_rendering_has_one_prefix() {
    let covered: Vec<_> = VARIANTS.iter().map(|row| name(&(row.make)())).collect();
    assert_eq!(covered, NAMES, "one row for each variant, in this order");

    let prefixes = prefixes();
    let mut wrong = Vec::new();
    for (row, name) in VARIANTS.iter().zip(NAMES) {
        let own = (row.make)().to_string();
        let texts = messages(row.make);
        let doubled = |text: &&String| text.contains("..");
        let repeated = |text: &&String| repeats_a_prefix(text, &prefixes);
        let excused = |text: &str| row.exceptions.iter().any(|start| text.starts_with(start));
        let broken = texts.iter().chain([&own]);
        let broken = broken.filter(|text| doubled(text) || repeated(text) && !excused(text));
        wrong.extend(broken.map(|text| format!("{name}: {text}")));
        // An exception has to be on the screen, or it is none.
        let shown = |start: &&&str| {
            texts
                .iter()
                .filter(repeated)
                .any(|t| t.starts_with(**start))
        };
        let unused = row.exceptions.iter().filter(|start| !shown(start));
        wrong.extend(unused.map(|start| format!("{name}: no message reads {start}")));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
