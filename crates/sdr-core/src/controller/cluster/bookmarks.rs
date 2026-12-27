//! The scanner panel uses the DSP's resolved bookmarks, lockouts and receiver
//! geometry. All replies travel in order with the normal scanner stop fence.
use super::{ClusterEvent, DspState, DspToUi, UiToDsp, mpsc};
use crate::messages::{ClusterStatus, SourceSelectionId};
use sdr_scanner::ChannelKey;
use std::ops::RangeInclusive;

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

    pub(super) fn route_owner(&self, state: &mut DspState, index: Option<usize>) {
        if let Self::Panel { keys, .. } = self {
            super::super::transcription::set_owner(state, index.map(|i| &keys[i].0));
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

// Stay within a conservative shared tuner band. A converter shifts the
// display range, never the hardware limit. The adapter still confirms
// every actual tune, including the first one.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn panel_geometry(state: &DspState) -> Result<(RangeInclusive<u64>, u32), String> {
    let offset = state.converter_offset_hz;
    let low = (24_000_000.0 - offset).max(0.0);
    let high = 1_700_000_000.0 - offset;
    if !offset.is_finite() || offset.fract() != 0.0 || high < low || high > f64::from(u32::MAX) {
        return Err("No supported cluster range for this converter".into());
    }
    // Leave ten percent on each edge of the sampled band. The planner
    // additionally limits coverage to the effective post-decimation rate.
    let guard = (state.sample_rate / 10.0).ceil() as u32;
    Ok((low as u64..=high as u64, guard))
}

pub(in crate::controller) fn start_bookmarks(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    source_id: SourceSelectionId,
    priority: bool,
) {
    if let Err(reason) = try_start(state, tx, source_id, priority) {
        let _ = tx.send(DspToUi::ClusterScanner(ClusterStatus::Failed(reason)));
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn try_start(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    source_id: SourceSelectionId,
    priority: bool,
) -> Result<(), String> {
    let center = state.center_freq as u64;
    super::check_source(state, source_id, center)?;
    let (range, guard) = panel_geometry(state)?;
    let channels: Vec<_> = state
        .scanner_channels
        .iter()
        .filter(|ch| !state.scanner.is_locked_out(&ch.key))
        .cloned()
        .collect();
    if channels.is_empty() {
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
                dwell_only: !state.radio.if_chain().squelch_active(),
            };
            super::begin(state, tx, rotation, events, None, true);
        }
        Err(reason) => {
            // Only a rejected plan can fall back. No hardware writes have
            // happened yet. Keep every bookmark in the ordinary rotation.
            tx.send(DspToUi::ClusterScanner(ClusterStatus::Sequential(reason)))
                .map_err(|_| "Scanner panel closed")?;
            super::super::scanner::handle_set_scanner_enabled(state, tx, true);
        }
    }
    Ok(())
}
