//! Proof that the IQ a scan session reads is one unbroken stream from the
//! tune it asked for.

use super::{
    ClusterEvent, DspState, DspToUi, IQ_GAP, IqLoss, SourceError, SourceType, bias, finish, log,
    mpsc, source, stop_source,
};
use sdr_pipeline::source_manager::Source;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Continuity {
    Airspy(IqLoss),
    Rtl(u64),
}

/// Why no confirmed stream followed a tune, as the end of a scan says it.
#[derive(Debug, thiserror::Error)]
pub(super) enum Unconfirmed {
    #[error("Could not tune: {0}")]
    Tune(String),
    #[error("{0}")]
    Stream(&'static str),
}

impl Unconfirmed {
    /// Without the words for the tune, after others that name what failed.
    pub(super) fn cause(self) -> String {
        match self {
            Self::Tune(cause) => cause,
            Self::Stream(reason) => reason.into(),
        }
    }
}

/// Tune to `center` and return the marker of the stream that follows.
pub(super) fn confirm_stream(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    center: f64,
    fresh: bool,
) -> Result<Continuity, Unconfirmed> {
    let source = state
        .source
        .as_mut()
        .ok_or(Unconfirmed::Stream("Receiver unavailable"))?;
    let rtl = state.source_type == SourceType::RtlSdr;
    let previous = source.read_segment();
    let result = if rtl || fresh {
        source.tune_fresh(center)
    } else {
        source.tune_now(center)
    };
    // Even a rolled-back tune can have restarted the hardware stream.
    state.frontend.reset_stream();
    if let Err(e) = result {
        if matches!(
            e,
            SourceError::TuneRestoreFailed { .. }
                | SourceError::NotRunning
                | SourceError::ReadFailed(_)
                | SourceError::Disconnected { .. }
        ) {
            bias::stop_after(state, tx, &e);
        }
        return Err(Unconfirmed::Tune(e.cause()));
    }
    let marker = stream_marker(&**source, rtl, previous).inspect_err(|_| {
        // A successful write to a different center invalidates the previous
        // tune. Without a fresh boundary neither center is safe to play.
        if center.to_bits() != state.center_freq.to_bits() {
            stop_source(state, tx, source::Ended::ChangeFailed);
        }
    })?;
    state.center_freq = center;
    Ok(marker)
}

/// The boundary that proves later reads belong to the new tune.
fn stream_marker(
    source: &dyn Source,
    rtl: bool,
    previous: Option<u64>,
) -> Result<Continuity, Unconfirmed> {
    if rtl {
        source
            .read_segment()
            .filter(|id| Some(*id) != previous)
            .map(Continuity::Rtl)
            .ok_or(Unconfirmed::Stream(
                "RTL-SDR did not start a fresh IQ stream",
            ))
    } else {
        // Taken after the tune: a restarted stream begins its read marker at
        // the loss already counted, which the first clean block repeats.
        source
            .iq_loss()
            .map(|loss| Continuity::Airspy(loss.read))
            .ok_or(Unconfirmed::Stream("No IQ continuity marker"))
    }
}

/// Reject discontinuous input before either FFT publication or demodulation.
pub(in crate::controller) fn accept_read(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    loss: Option<IqLoss>,
) -> bool {
    let Some(session) = &state.scan.cluster else {
        return true;
    };
    let continuous = match session.continuity {
        Continuity::Airspy(previous) => loss == Some(previous),
        Continuity::Rtl(segment) => {
            state.source.as_ref().and_then(|s| s.read_segment()) == Some(segment)
        }
    };
    if !continuous {
        let _ = finish(state, tx, ClusterEvent::Failed(IQ_GAP.into()), log::IQ_GAP);
    }
    continuous
}
