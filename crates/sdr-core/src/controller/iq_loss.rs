//! Session loss follows the producer. WAV gaps follow successful writes.
//! Never infer lost pairs from queue depth, timing or the size of a DSP read.

use super::{DspState, DspToUi, mpsc};
use crate::messages::{IqLoss, IqRecordingSummary, SourceSelectionId};
use sdr_pipeline::source_manager::IqLossSnapshot;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Status {
    source_id: SourceSelectionId,
    last: IqLoss,
    updated: Option<Instant>,
    recording: Recording,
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

    pub fn begin(&mut self, current: Option<IqLossSnapshot>) {
        self.recording = Recording {
            opened: current.unwrap_or_default().total,
            ..Default::default()
        };
    }

    pub fn written(&mut self, current: Option<IqLossSnapshot>) {
        if let Some(snapshot) = current {
            self.recording.first.get_or_insert(snapshot.read);
            self.recording.last = snapshot.read;
        }
    }

    pub fn observe(
        &mut self,
        current: Option<IqLossSnapshot>,
        tx: &mpsc::Sender<DspToUi>,
        final_read: bool,
    ) {
        let Some(snapshot) = current else {
            return;
        };
        let lost = snapshot.total;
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

#[derive(Default)]
struct Recording {
    opened: IqLoss,
    first: Option<IqLoss>,
    last: IqLoss,
}

impl Recording {
    fn lost(&self, end: IqLossSnapshot) -> IqLoss {
        // A gap between two written blocks belongs to this WAV even if both
        // were queued before it opened. A gap before its first sample does not.
        let gaps = self.last.since(self.first.unwrap_or_default());
        // A queue overrun or a driver run ending during a retune can
        // leave losses beyond the final queued marker. Count those since open.
        // A reader can see a block just before its marker is published.
        let tail = end.total.since(IqLoss {
            driver: end
                .queued
                .driver
                .max(self.opened.driver)
                .max(self.last.driver),
            bridge: end
                .queued
                .bridge
                .max(self.opened.bridge)
                .max(self.last.bridge),
        });
        IqLoss {
            driver: gaps.driver.saturating_add(tail.driver),
            bridge: gaps.bridge.saturating_add(tail.bridge),
        }
    }
}

pub(super) fn stop_recording(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    write_error: Option<String>,
) -> bool {
    let Some(writer) = state.iq_writer.take() else {
        return false;
    };
    // Freeze the boundary before WAV finalization or receiver shutdown can
    // stall the DSP reader and cause unrelated queue overruns.
    let current = state.source.as_ref().and_then(|source| source.iq_loss());
    drop(writer);
    state.iq_loss.observe(current, tx, true);
    let summary = IqRecordingSummary {
        lost: state.iq_loss.recording.lost(current.unwrap_or_default()),
        write_error,
    };
    let _ = tx.send(DspToUi::IqRecordingStopped(summary));
    true
}
