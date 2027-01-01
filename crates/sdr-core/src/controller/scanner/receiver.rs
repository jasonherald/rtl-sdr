//! The receiver's part of a hop: which tune it takes, and what its answer
//! means for the scan.

use super::HopFailure;
use crate::controller::{DspState, DspToUi, Source, SourceType, mpsc, source as sources};

/// Shown when an Airspy answers a hop that it is not running. The error's
/// own words, "not running", name neither the receiver nor a way out.
const AIRSPY_ENDED_TEXT: &str =
    "Scanner stopped. Airspy reception has ended. Press Play to start it again.";

/// The receiver of a hop: which of its two tunes the hop calls, and which
/// of its answers end the scan.
#[derive(Clone, Copy)]
pub(super) struct HopReceiver {
    source_type: SourceType,
    running: bool,
}

impl HopReceiver {
    pub(super) fn of(state: &DspState) -> Self {
        Self {
            source_type: state.source_type,
            running: state.running,
        }
    }

    /// A failed local RTL-SDR write can invalidate the old tune, so a
    /// running one takes the tune that recovers it, as a live satellite
    /// handoff does. The other sources keep their deferred and pre-start
    /// tuning.
    fn tunes_live(self) -> bool {
        self.running && self.source_type == SourceType::RtlSdr
    }

    /// What to tell the user when `error` ends the scan, or `None` for a
    /// refusal that costs this channel only.
    ///
    /// A restore that failed leaves any receiver on an unknown tune. An
    /// Airspy that is not running has no stream left: the next read
    /// would stop the source, say only "not running" and leave the
    /// scanner switched on. A manual tune stops the source for both.
    fn lost_text(self, error: &sdr_types::SourceError) -> Option<String> {
        use sdr_types::SourceError::{NotRunning, TuneRestoreFailed};
        match error {
            // The error names the failed change in lower case, as errors do.
            TuneRestoreFailed { .. } => {
                Some(format!("Scanner stopped. {}", sources::sentence(error)))
            }
            NotRunning if sources::airspy_stream_lost(self.source_type, error) => {
                Some(AIRSPY_ENDED_TEXT.into())
            }
            _ => None,
        }
    }
}

pub(super) fn tune_scanner_source(
    source: Option<&mut (dyn Source + 'static)>,
    receiver: HopReceiver,
    dsp_tx: &mpsc::Sender<DspToUi>,
    freq_f64: f64,
) -> Result<(), HopFailure> {
    if let Some(source) = source {
        let result = if receiver.tunes_live() {
            source.tune_now(freq_f64)
        } else {
            source.tune(freq_f64)
        };
        if let Err(error) = result {
            tracing::warn!(?error, "scanner retune failed");
            if matches!(error, sdr_types::SourceError::Disconnected { .. }) {
                return Err(HopFailure::Unplugged(error));
            }
            let Some(text) = receiver.lost_text(&error) else {
                return Err(HopFailure::Rejected);
            };
            let _ = dsp_tx.send(DspToUi::ScannerTuneLost(Some(text)));
            return Err(HopFailure::LostTune);
        }
    }
    Ok(())
}
