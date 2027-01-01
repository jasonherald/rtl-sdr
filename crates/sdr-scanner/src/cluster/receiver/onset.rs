//! Keep the first three demodulated intervals private until the fourth
//! verifies the same call. Publish each original interval once, in order.
//! An interrupted check releases only silence, preserving the sample clock.

use super::{
    AudioClock, ClusterBlock, ClusterDetector, ClusterSelector, GateReport, Selection, Stereo,
};

// The detector normally looks every 10 ms. Three intervals cover NFM
// settling, then one more open interval confirms the carrier persists.
pub(super) const HISTORY: usize = 3;

struct Interval {
    end: u64,
    power: f32,
    selection: Selection,
    audio: Vec<Stereo>,
}

pub(super) struct PreRoll {
    slot: Option<usize>,
    history: [Interval; HISTORY],
    len: usize,
}

pub(super) enum Decision {
    Normal,
    Hold,
    Confirmed(Selection),
}

impl Decision {
    pub(super) fn confirmed(&self) -> Option<Selection> {
        match self {
            Self::Confirmed(selection) => Some(*selection),
            Self::Normal | Self::Hold => None,
        }
    }
}

impl PreRoll {
    pub(super) fn new(frames: usize) -> Self {
        Self {
            slot: None,
            history: std::array::from_fn(|_| Interval {
                end: 0,
                power: 0.0,
                selection: Selection::default(),
                audio: Vec::with_capacity(frames),
            }),
            len: 0,
        }
    }

    pub(super) fn reset(&mut self) {
        self.slot = None;
        self.len = 0;
    }

    pub(super) fn start(&mut self, detector: &ClusterDetector, index: usize) {
        self.slot = detector.onset_slot(index);
    }

    pub(super) fn check(
        &mut self,
        detector: &ClusterDetector,
        selector: &mut ClusterSelector,
        gates: Option<GateReport>,
    ) -> Decision {
        let Some(slot) = self.slot.take() else {
            return Decision::Normal;
        };
        let full = self.len == HISTORY;
        let verified = gates
            .filter(|_| detector.sustained(slot))
            .and_then(|gate| selector.verify_onset(slot, gate, full));
        match verified {
            None => Decision::Normal,
            Some(selection) if full => Decision::Confirmed(selection),
            Some(_) => {
                self.slot = Some(slot);
                Decision::Hold
            }
        }
    }

    pub(super) fn hold(&mut self, end: u64, selection: Selection, power: f32, audio: &[Stereo]) {
        let item = &mut self.history[self.len];
        item.end = end;
        item.power = power;
        item.selection = selection;
        item.audio.clear();
        item.audio.extend_from_slice(audio);
        self.len += 1;
    }

    pub(super) fn release(
        &mut self,
        confirmed: Option<Selection>,
        clock: &mut AudioClock,
        stride: usize,
        emit: &mut impl FnMut(ClusterBlock<'_>) -> bool,
    ) {
        for item in &mut self.history[..self.len] {
            let count = clock.advance(stride, confirmed.map(|_| item.audio.len()));
            if confirmed.is_none() {
                item.audio.clear();
                item.audio.resize(count, Stereo::default());
            }
            let selection = confirmed.unwrap_or(item.selection);
            // Neither a pending nor a confirmed probe can request rotation.
            emit(ClusterBlock {
                end_sample: item.end,
                if_power: confirmed.map(|_| item.power),
                selection,
                audible: selection.audible,
                audio: &item.audio,
                tone_audio: &[],
                change: None,
            });
        }
        self.len = 0;
    }
}
