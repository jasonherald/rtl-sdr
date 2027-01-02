//! The scanner panel uses the DSP's resolved bookmarks, lockouts and receiver
//! geometry. All replies travel in order with the normal scanner stop fence.
use super::plan::StartError;
use super::{ClusterEvent, DspState, DspToUi, StopReason, UiToDsp, mpsc};
use crate::messages::{ClusterStatus, SourceSelectionId};
use sdr_scanner::ChannelKey;

pub(super) enum Subscriber {
    Engine(mpsc::Sender<ClusterEvent>),
    Panel {
        tx: mpsc::Sender<DspToUi>,
        keys: Vec<(ChannelKey, f64)>,
        priority: bool,
        dwell_only: bool,
        restarting: bool,
    },
}

impl Subscriber {
    pub(super) fn is_panel(&self) -> bool {
        matches!(self, Self::Panel { .. })
    }

    /// Whether the scan ends for an edit and is to start again.
    pub(super) fn is_edited(&self) -> bool {
        matches!(
            self,
            Self::Panel {
                restarting: true,
                ..
            }
        )
    }

    pub(super) fn route_owner(&self, state: &mut DspState, index: Option<usize>) {
        if let Self::Panel { keys, .. } = self {
            super::super::transcription::set_owner(state, index.map(|i| &keys[i].0));
        }
    }

    pub(super) fn route_transcript(&self, state: &mut DspState, block: &super::ClusterBlock<'_>) {
        if self.is_panel() {
            // Silent intervals still retry a pending visit boundary.
            let audible = block.audible.is_some() && block.audible == block.selection.owner;
            super::super::transcription::send_cluster(state, audible, block.audio);
        }
    }

    pub(super) fn send(&self, event: ClusterEvent) -> Result<(), ()> {
        let (tx, keys, dwell_only, restarting) = match self {
            Self::Engine(events) => return events.send(event).map_err(|_| ()),
            Self::Panel {
                tx,
                keys,
                dwell_only,
                restarting,
                ..
            } => (tx, keys, dwell_only, restarting),
        };
        let status = match event {
            ClusterEvent::Started { .. } => return Ok(()),
            ClusterEvent::Window {
                index,
                total,
                center_hz,
            } => ClusterStatus::Window {
                index,
                total,
                center_hz,
                dwell_only: *dwell_only,
            },
            ClusterEvent::Owner(owner) => ClusterStatus::Owner(owner.map(|i| keys[i].clone())),
            ClusterEvent::Stopped if *restarting => return Ok(()),
            ClusterEvent::Stopped => ClusterStatus::Stopped,
            ClusterEvent::Rejected(reason) | ClusterEvent::Failed(reason) => {
                ClusterStatus::Failed(reason)
            }
        };
        tx.send(DspToUi::ClusterScanner(status)).map_err(|_| ())
    }

    /// Send the last event of a scan. If the receiver is `lost`, the user
    /// has read so, and the panel only switches off, also when an edit was
    /// about to restart the scan.
    pub(super) fn end(&self, event: ClusterEvent, lost: bool) -> Result<(), ()> {
        match self {
            Self::Panel { tx, .. } if lost => tx
                .send(DspToUi::ClusterScanner(ClusterStatus::Stopped))
                .map_err(|_| ()),
            _ => self.send(event),
        }
    }

    /// Retire the old snapshot before mutating it. Keep the switch on for
    /// a rebuild, but still report any failure restoring the manual tune.
    pub(super) fn prepare_edit(&mut self, cmd: &UiToDsp) -> Option<bool> {
        let Self::Panel {
            restarting,
            priority,
            ..
        } = self
        else {
            return None;
        };
        if matches!(
            cmd,
            UiToDsp::UpdateScannerChannels(_)
                | UiToDsp::LockoutScannerChannel(_)
                | UiToDsp::UnlockScannerChannel(_)
                | UiToDsp::SetSquelch(_)
                | UiToDsp::SetSquelchEnabled(_)
                | UiToDsp::SetAutoSquelch(_)
                | UiToDsp::SetVoiceSquelchMode(_)
                | UiToDsp::SetVoiceSquelchThreshold(_)
                | UiToDsp::SetCtcssThreshold(_)
                | UiToDsp::SetSoftwareAgc(_)
                | UiToDsp::SetHighPass(_)
                | UiToDsp::SetDeemphasis(_)
                | UiToDsp::SetNotchEnabled(_)
                | UiToDsp::SetNotchFrequency(_)
                | UiToDsp::SetConverterOffset(_)
                | UiToDsp::SetDecimation(_)
                | UiToDsp::SetSampleRate { .. }
        ) {
            *restarting = true;
            Some(*priority)
        } else {
            None
        }
    }
}

pub(in crate::controller) fn start_bookmarks(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    source_id: SourceSelectionId,
    priority: bool,
    why: StopReason,
) {
    if let Err(reason) = try_start(state, tx, source_id, priority, why) {
        super::log::not_started(state, reason.name());
        let _ = tx.send(DspToUi::ClusterScanner(ClusterStatus::Failed(
            reason.to_string(),
        )));
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn try_start(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    source_id: SourceSelectionId,
    priority: bool,
    why: StopReason,
) -> Result<(), StartError> {
    let center = state.center_freq as u64;
    super::check_source(state, source_id, center)?;
    let (range, panel_guard) = sdr_scanner::cluster::panel_geometry(
        state.converter_offset_hz,
        state.sample_rate,
        0..=u32::MAX,
    )
    .ok_or(StartError::Converter)?;
    let guard = super::even_span::guard_hz(state.source_type, state.sample_rate, panel_guard);
    let channels: Vec<_> = state
        .scan
        .channels
        .iter()
        .filter(|ch| !state.scan.scanner.is_locked_out(&ch.key))
        .cloned()
        .collect();
    if channels.is_empty() {
        super::log::nothing_to_scan(state, why);
        let _ = tx.send(DspToUi::ScannerEmptyRotation);
        return Ok(());
    }
    let keys = channels
        .iter()
        .map(|ch| (ch.key.clone(), ch.bandwidth))
        .collect();
    match super::prepare(state, channels, center, guard, priority, Some(range)) {
        Ok(rotation) => {
            let events = Subscriber::Panel {
                tx: tx.clone(),
                keys,
                priority,
                restarting: false,
                dwell_only: !state.radio.any_squelch_preference(),
            };
            super::begin(state, tx, rotation, events, None, true, why);
        }
        Err(reason) => scan_sequentially(state, tx, reason)?,
    }
    Ok(())
}

/// Only a rejected plan can fall back. No hardware writes have happened yet.
/// Keep every bookmark in the ordinary rotation.
fn scan_sequentially(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    reason: String,
) -> Result<(), StartError> {
    tx.send(DspToUi::ClusterScanner(ClusterStatus::Sequential(reason)))
        .map_err(|_| StartError::PanelClosed)?;
    super::log::not_started(state, super::log::PLAN_REJECTED);
    super::super::scanner::handle_set_scanner_enabled(state, tx, true);
    Ok(())
}
