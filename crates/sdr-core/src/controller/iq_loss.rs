//! Receiver status spans a Play session. Each WAV has a separate baseline.
//! Never infer lost pairs from queue depth, timing or the size of a DSP read.

use super::{DspState, DspToUi, mpsc};
use crate::messages::{IqLoss, IqRecordingSummary, SourceSelectionId};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Status {
    source_id: SourceSelectionId,
    last: IqLoss,
    updated: Option<Instant>,
    baseline: IqLoss,
}

impl Status {
    pub fn open(&mut self, source_id: SourceSelectionId, tx: &mpsc::Sender<DspToUi>) {
        *self = Self {
            source_id,
            ..Default::default()
        };
        let _ = tx.send(DspToUi::IqLossChanged {
            source_id,
            lost: self.last,
        });
    }

    pub fn begin(&mut self, current: Option<IqLoss>) {
        self.baseline = current.unwrap_or_default();
    }

    pub fn observe(
        &mut self,
        current: Option<IqLoss>,
        tx: &mpsc::Sender<DspToUi>,
        final_read: bool,
    ) {
        let Some(lost) = current else {
            return;
        };
        if lost == self.last {
            return;
        }
        // Report the first loss immediately, then at most once a second,
        // always flushing the exact totals on writer close and receiver stop.
        if !final_read
            && self
                .updated
                .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
        {
            return;
        }
        self.last = lost;
        self.updated = Some(Instant::now());
        tracing::warn!(
            driver = lost.driver,
            bridge = lost.bridge,
            "receiver lost IQ pairs"
        );
        let _ = tx.send(DspToUi::IqLossChanged {
            source_id: self.source_id,
            lost,
        });
    }
}

pub(super) fn stop_recording(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    error: Option<String>,
) -> bool {
    if state.iq_writer.take().is_none() {
        return false;
    }
    finish(state, tx, true, error);
    true
}

pub(super) fn closed(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, recording: bool) {
    finish(state, tx, recording, None);
}

fn finish(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    recording: bool,
    write_error: Option<String>,
) {
    let current = state.source.as_ref().and_then(|source| source.iq_loss());
    let status = &mut state.iq_loss;
    status.observe(current, tx, true);
    if recording {
        let summary = IqRecordingSummary {
            lost: status.last.since(status.baseline),
            write_error,
        };
        let _ = tx.send(DspToUi::IqRecordingStopped(summary));
    }
}
