//! The visits of a bookmark scan: each read goes to the window that is tuned,
//! and its end is the tune to the next one.

use super::log::Log;
use super::{Continuity, Subscriber, enter};
use crate::controller::scanner::log::StopReason;
use crate::controller::{DspState, DspToUi, audio, mpsc};
use crate::messages::{ClusterEvent, ClusterSpeech};
use sdr_scanner::cluster::{ClusterBlock, ClusterRotation};

pub(super) struct Bookmarks {
    pub(super) rotation: ClusterRotation,
    base: u64,
    pub(super) events: Subscriber,
    speech: Option<mpsc::SyncSender<ClusterSpeech>>,
    pub(super) owner: Option<usize>,
    end: u64,
    log: Log,
}

impl Bookmarks {
    pub(super) fn new(
        rotation: ClusterRotation,
        events: Subscriber,
        speech: Option<mpsc::SyncSender<ClusterSpeech>>,
        log: Log,
    ) -> Self {
        Self {
            rotation,
            base: 0,
            events,
            speech,
            owner: None,
            end: 0,
            log,
        }
    }

    /// Call before the receiver is tuned back.
    pub(super) fn log_stop(&mut self, state: &mut DspState, reason: StopReason) {
        let panel = self.events.is_panel();
        let edit = self.events.is_edited();
        self.log.stop(state, &self.rotation, panel, reason, edit);
    }

    pub(super) fn push(
        &mut self,
        state: &mut DspState,
        tx: &mpsc::Sender<DspToUi>,
        input: &[sdr_types::Complex],
    ) -> Result<Option<Continuity>, String> {
        self.log.tick(state);
        let mut status = Ok(());
        let advance = self
            .rotation
            .push(input, |mut block| {
                if status.is_err() {
                    return;
                }
                self.log.heard(state, &block);
                if self.owner != block.selection.owner {
                    self.owner = block.selection.owner;
                    self.events.route_owner(state, self.owner);
                    if self.events.send(ClusterEvent::Owner(self.owner)).is_err() {
                        self.log.client_gone();
                        status = Err("Cluster subscriber disconnected");
                        return;
                    }
                }
                self.events.route_transcript(state, &block);
                block.end_sample += self.base;
                status = send_speech(&mut self.speech, self.end, &block);
                self.end = block.end_sample;
                state.bufs.audio.extend_from_slice(block.audio);
            })
            .map_err(|e| e.to_string())?;
        status?;
        if !state.bufs.audio.is_empty() {
            audio::play(state, tx, state.bufs.audio.len());
        }
        if advance {
            self.log.hop(state);
            let (marker, visit) = enter(state, tx, &self.rotation)
                .inspect_err(|_| self.log.hop_failed(state, &self.rotation))?;
            self.log.arrived(&self.rotation);
            self.base = self.end;
            self.events.send(visit).map_err(|()| {
                self.log.client_gone();
                "Cluster subscriber disconnected"
            })?;
            return Ok(Some(marker));
        }
        Ok(None)
    }
}

fn send_speech(
    speech: &mut Option<mpsc::SyncSender<ClusterSpeech>>,
    start: u64,
    block: &ClusterBlock<'_>,
) -> Result<(), &'static str> {
    if let (Some(channel_index), Some(output)) = (block.audible, speech.as_ref()) {
        let mut audio = arrayvec::ArrayVec::new();
        audio
            .try_extend_from_slice(block.audio)
            .map_err(|_| "Cluster speech packet overflow")?;
        let packet = ClusterSpeech {
            channel_index,
            samples: start..block.end_sample,
            audio,
        };
        if let Err(mpsc::TrySendError::Disconnected(_)) = output.try_send(packet) {
            *speech = None;
        }
    }
    Ok(())
}
