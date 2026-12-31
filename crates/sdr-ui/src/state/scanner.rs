//! The command and reply channels are FIFO. Count explicit scanner stops
//! until their replies arrive, even across rapid off/on/off sequences.
//! A new scan cannot produce any hops before the preceding stop reply.

use super::voice_choice::VoiceChoice;
use crate::messages::{DspToUi, UiToDsp};
use std::cell::Cell;

#[derive(Default)]
pub(crate) struct ScannerHandoff {
    stop: Cell<Pending>,
    /// Goes back on the selector after a channel with its own setting.
    pub(crate) voice: VoiceChoice,
}

#[derive(Default, Clone, Copy)]
pub(super) struct Pending {
    stops: usize,
    missed_hop: bool,
    restarted: bool,
    edits: Edits,
}

/// During a restart only the device-level voice gate carries over to
/// channels with no override. The next accepted hop owns the dial.
pub(crate) enum ScannerStop {
    InheritVoice,
    Reconcile(Edits),
}

/// Each control can be changed independently after requesting a stop.
#[derive(Default, Clone, Copy)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct Edits {
    pub center: bool,
    pub offset: bool,
    pub mode: bool,
    pub bandwidth: bool,
    pub ctcss: bool,
    pub voice: bool,
}

impl ScannerHandoff {
    pub(crate) fn pending(&self) -> bool {
        self.stop.get().stops != 0
    }

    pub(super) fn after_command(&self, command: &UiToDsp) -> Pending {
        let mut next = self.stop.get();
        match command {
            UiToDsp::SetScannerEnabled(false) => {
                next.stops += 1;
                next.restarted = false;
                next.edits = Edits::default();
            }
            _ if next.stops == 0 => {}
            UiToDsp::SetScannerEnabled(true) => next.restarted = true,
            UiToDsp::Tune { .. } => next.edits.center = true,
            UiToDsp::SetDemodMode(_) => next.edits.mode = true,
            UiToDsp::SetBandwidth(_) => next.edits.bandwidth = true,
            UiToDsp::SetCtcssMode(_) => next.edits.ctcss = true,
            UiToDsp::SetVoiceSquelchMode(_) | UiToDsp::SetVoiceSquelchThreshold(_) => {
                next.edits.voice = true;
            }
            _ => {}
        }
        next
    }

    pub(super) fn commit(&self, next: Pending) {
        self.stop.set(next);
    }

    /// A successful satellite or WEFAX tune can be mirrored without
    /// sending a second `Tune` command through `AppState`.
    pub(crate) fn note_confirmed_center(&self) {
        let mut pending = self.stop.get();
        if pending.stops != 0 {
            pending.edits.center = true;
            self.stop.set(pending);
        }
    }

    // Covers both direct spectrum gestures and AppState commands.
    pub(super) fn note_offset(&self) {
        let mut pending = self.stop.get();
        if pending.stops != 0 {
            pending.edits.offset = true;
            self.stop.set(pending);
        }
    }

    pub(crate) fn stale(&self, event: &DspToUi) -> bool {
        let mut pending = self.stop.get();
        if pending.stops == 0 {
            // Only a successful replacement hop supersedes the missed
            // one. Idle and rejected channels leave the radio untouched.
            if pending.missed_hop
                && matches!(
                    event,
                    DspToUi::ScannerActiveChannelChanged { key: Some(_), .. }
                )
            {
                self.stop.set(Pending::default());
            }
            return false;
        }
        match event {
            DspToUi::ScannerActiveChannelChanged { key, .. } => {
                pending.missed_hop |= key.is_some();
                self.stop.set(pending);
                true
            }
            DspToUi::ClusterScanner(_)
            | DspToUi::ScannerRetuneFailed(_)
            | DspToUi::ScannerStateChanged(_)
            | DspToUi::ScannerEmptyRotation
            | DspToUi::ScannerMutexStopped(
                crate::messages::ScannerMutexReason::ScannerStoppedForRecording,
            ) => true,
            // A centering hop can echo zero immediately before the
            // channel event. Don't erase a newer offset or dial gesture.
            DspToUi::VfoOffsetAdjusted(_) => {
                pending.restarted || pending.edits.center || pending.edits.offset
            }
            _ => false,
        }
    }

    /// Only reconcile an actual hop missed by GTK, after the final stop.
    pub(crate) fn finish(&self) -> Option<ScannerStop> {
        let mut pending = self.stop.take();
        pending.stops = pending.stops.checked_sub(1)?;
        if pending.stops != 0 {
            self.stop.set(pending);
            return None;
        }
        if !pending.missed_hop {
            return None;
        }
        if pending.restarted {
            // If the new rotation turns out to be empty, its stop reply
            // still needs to reconcile the last successful tune.
            self.stop.set(Pending {
                missed_hop: true,
                ..Pending::default()
            });
            return (!pending.edits.voice).then_some(ScannerStop::InheritVoice);
        }
        Some(ScannerStop::Reconcile(pending.edits))
    }
}
